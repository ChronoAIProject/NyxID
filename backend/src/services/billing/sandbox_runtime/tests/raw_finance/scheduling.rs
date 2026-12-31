use super::*;
use crate::services::billing::sandbox_usage::{
    ApplicationPass,
    hold::{self, Reason},
};

#[tokio::test]
async fn competing_claim_skips_the_event_until_the_next_pass() {
    use super::hold_trace::HoldTrace;
    use crate::services::transaction_service::begin_journaled;
    use tracing::instrument::WithSubscriber;

    let f = fixture("sandbox_event_claim").await;
    let (_, billing, event, _, _) = super::super::raw_eligibility::ready_fact(&f).await;
    let events = f.db.collection::<EventRecord>(EVENTS);
    let row = raw_event_status(&events, event["event_id"].as_str().unwrap()).await;
    let mut owner = begin_journaled(&f.db).await.unwrap();
    assert!(hold::claim(&events, &row, &mut owner).await.unwrap());

    // The owner is still writing. Other readers still see the event as due.
    let mut pass = ApplicationPass::default();
    let trace = HoldTrace::default();
    hold::with_test_warnings(async {
        assert!(
            billing
                .apply_sandbox_usage_in_pass(&mut pass)
                .await
                .unwrap()
        );
        assert!(
            !billing
                .apply_sandbox_usage_in_pass(&mut pass)
                .await
                .unwrap()
        );
    })
    .with_subscriber(trace.subscriber())
    .await;
    trace.assert_attempts(&[]);
    owner.abort_transaction().await.unwrap();

    // Pin another worker's snapshot before the next pass commits the booking.
    let mut stale = begin_journaled(&f.db).await.unwrap();
    let pending = events
        .find_one(doc! {"_id":&row.receipt_id})
        .session(&mut stale)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.financial_status, FinancialStatus::Pending);
    assert_eq!(pending.next_attempt_at, row.next_attempt_at);
    assert!(pending.hold_reason.is_none());
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert!(!hold::claim(&events, &pending, &mut stale).await.unwrap());
    stale.abort_transaction().await.unwrap();
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn retry_schedule_follows_the_current_reason() {
    let f = fixture("sandbox_retry_schedule").await;
    let (_, billing, event, _, _) = super::super::raw_eligibility::ready_fact(&f).await;
    let id = event["event_id"].as_str().unwrap();
    let events = f.db.collection::<EventRecord>(EVENTS);
    let mut row = raw_event_status(&events, id).await;
    for (reason, seconds) in [5, 10, 20, 40, 80, 160, 300, 300]
        .into_iter()
        .map(|s| (Reason::EvidenceUnproven, s))
        .chain([(Reason::ProviderUnproven, 5)])
    {
        let before = bson::DateTime::now().timestamp_millis();
        hold::persist(&events, &row, reason, None).await.unwrap();
        let after = bson::DateTime::now().timestamp_millis();
        row = raw_event_status(&events, id).await;
        let attempted = row.next_attempt_at.timestamp_millis() - seconds * 1_000;
        assert!((before..=after).contains(&attempted));
        assert_eq!(row.hold_reason.as_deref(), Some(reason.as_str()));
        assert_eq!(row.hold_delay_ms, Some(seconds * 1_000));
    }
    retry_raw_event(&f, id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let done = raw_event_status(&events, id).await;
    assert_eq!(done.financial_status, FinancialStatus::Applied);
    assert!(done.hold_delay_ms.is_none() && done.untried_siblings.is_none());
    f.db.drop().await.unwrap();
}

async fn template(f: &Fixture) -> Document {
    let (_, _, event, _, _) = super::super::raw_eligibility::ready_fact(f).await;
    f.db.collection::<Document>(EVENTS)
        .find_one(doc! {"event_id":event["event_id"].as_str().unwrap()})
        .await
        .unwrap()
        .unwrap()
}

async fn selected(
    f: &Fixture,
    template: &Document,
    pending: i64,
    held: i64,
    group: Option<&str>,
    sibling: Option<i64>,
) -> Vec<EventRecord> {
    let docs = f.db.collection::<Document>(EVENTS);
    docs.delete_many(doc! {}).await.unwrap();
    let rows = (0..held + pending).map(|index| {
        let mut row = template.clone();
        let id = format!("row-{index:03}");
        row.extend(
            doc! {"_id":&id,"event_id":&id,"stream_id":&id,"producer_namespace":&id,"owner_id":&id,
            "financial_status":if index < held { "held" } else { "pending" },
            "next_attempt_at":bson::DateTime::from_millis(index)},
        );
        if let Some(group) = group.filter(|_| index < 32) {
            row.insert(group, "first");
        }
        if sibling == Some(index) {
            row.insert("untried_siblings", true);
        }
        row
    });
    docs.insert_many(rows).await.unwrap();
    let events = f.db.collection::<EventRecord>(EVENTS);
    let mut pass = ApplicationPass::default();
    let mut rows = Vec::new();
    for _ in 0..ApplicationPass::LIMIT {
        let Some(row) = pass.next(&events).await.unwrap() else {
            break;
        };
        events
            .delete_one(doc! {"_id":&row.receipt_id})
            .await
            .unwrap();
        rows.push(row);
    }
    rows
}

#[tokio::test]
async fn application_pass_attempts_each_unreadable_receipt_once() {
    let f = fixture("sandbox_pass_decode").await;
    let template = template(&f).await;
    let docs = f.db.collection::<Document>(EVENTS);
    let events = f.db.collection::<EventRecord>(EVENTS);
    for state in ["pending", "held"] {
        docs.delete_many(doc! {}).await.unwrap();
        let mut valid = template.clone();
        valid.extend(
            doc! {"financial_status":state,"next_attempt_at":bson::DateTime::from_millis(2)},
        );
        docs.insert_one(valid).await.unwrap();
        let unreadable = doc! {
            "_id":bson::oid::ObjectId::new(),"validation_status":"validated",
            "financial_status":state,"next_attempt_at":bson::DateTime::from_millis(1),
        };
        docs.insert_one(&unreadable).await.unwrap();
        let mut pass = ApplicationPass::default();
        assert!(matches!(pass.next(&events).await, Err(Error::Database(_))));
        let row = pass.next(&events).await.unwrap().unwrap();
        assert_eq!(row.receipt_id, template.get_str("_id").unwrap());
        events
            .delete_one(doc! {"_id":row.receipt_id})
            .await
            .unwrap();
        assert!(pass.next(&events).await.unwrap().is_none());
        assert_eq!(docs.find_one(doc! {}).await.unwrap(), Some(unreadable));
        assert!(matches!(
            ApplicationPass::default().next(&events).await,
            Err(Error::Database(_))
        ));
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn application_pass_shares_slots_between_first_attempts_and_retries() {
    let f = fixture("sandbox_pass_slots").await;
    let template = template(&f).await;
    for (pending, held, expected) in [(32, 32, 16), (3, 32, 3), (32, 3, 29)] {
        let rows = selected(&f, &template, pending, held, None, None).await;
        assert_eq!(rows.len(), 32);
        assert_eq!(
            rows.iter()
                .filter(|r| r.financial_status == FinancialStatus::Pending)
                .count(),
            expected
        );
    }
    let rows = selected(&f, &template, 32, 32, None, Some(31)).await;
    assert_eq!(rows.len(), 32);
    assert_eq!(rows[0].receipt_id, "row-031");
    assert_eq!(rows[0].untried_siblings, Some(true));
    assert_eq!(rows[1].receipt_id, "row-032");
    assert_eq!(rows[15].receipt_id, "row-046");
    assert_eq!(rows[16].receipt_id, "row-000");
    assert_eq!(rows[31].receipt_id, "row-015");
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn application_pass_accounts_for_each_producer_and_owner() {
    let f = fixture("sandbox_pass_accounts").await;
    let template = template(&f).await;
    for group in ["producer_namespace", "owner_id"] {
        let rows = selected(&f, &template, 0, 48, Some(group), None).await;
        assert_eq!(rows.len(), 32);
        assert_eq!(rows[15].receipt_id, "row-015");
        assert_eq!(rows[16].receipt_id, "row-032");
        assert_eq!(rows[31].receipt_id, "row-047");
    }
    f.db.drop().await.unwrap();
}

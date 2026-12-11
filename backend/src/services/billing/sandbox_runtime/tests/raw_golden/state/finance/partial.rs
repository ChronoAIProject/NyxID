use super::*;
use crate::models::{
    sandbox_rate_card::SandboxRateCard,
    sandbox_usage::{EventRecord, FinancialStatus, ValidationStatus},
};

const FINAL_EVENT: &str = "c1-allocated-v2-failed.json";
const STATEMENT: &str = "c3-allocated-statement.json";
const CORRECTION_ID: &str = "00000000-0000-4000-8000-000000000101";
const STATEMENT_ID: &str = "00000000-0000-4000-8000-000000000102";
const PIN_ID: &str = "fixture-partial-cpu";

pub(super) async fn seed_predecessor(f: &Fixture, prior: &Value) {
    let (_, start_ms, end_ms, rate) = candidate_event(prior);
    let cards = f.db.collection::<SandboxRateCard>(RATES);
    let mut card = cards.find_one(doc! {"version": 1}).await.unwrap().unwrap();
    let cpu = card
        .prices
        .iter_mut()
        .find(|price| price.metric == BillingMetric::SandboxCpuMillisSeconds)
        .unwrap();
    cpu.credits_per_unit = rate;
    let pin = PriceSegment {
        start_ms,
        end_ms,
        rate_card_id: PIN_ID.into(),
        rate_card_version: 2,
        lago_metric_code: cpu.lago_metric_code.clone(),
        rate,
        tax: Some(crate::services::billing::taxes::zero_snapshot()),
    };
    card.id = pin.rate_card_id.clone();
    card.version = pin.rate_card_version;
    card.effective_from = chrono::DateTime::from_timestamp_millis(end_ms).unwrap();
    cards.insert_one(card).await.unwrap();
    assert_eq!(
        metric(f, prior, Some(pin)).await.unwrap(),
        FactApplicationStatus::Applied
    );
}

pub(super) async fn run(
    f: &Fixture,
    fixture: &Configurable,
    router: &Router,
    replay: bool,
    step: &Value,
) {
    if !replay {
        super::super::process_validation(f).await;
    }
    let (mut event, _, _, _) = candidate_event(&step["candidate"]);
    event["event_id"] = json!(CORRECTION_ID);
    event["sequence"] = json!("6");
    event["previous_event_digest"] = json!(digest(&file(FINAL_EVENT)));
    let bytes = serde_json::to_vec(&event).unwrap();
    let payload_digest = digest(&bytes);
    let auth = Some(fixture.seed_credential.as_str());
    let (status, _, accepted) =
        request(router, auth, "POST", super::super::EVENTS_PATH, bytes).await;
    let receipt_id = accepted["receipt"]["receipt_id"].as_str().unwrap();
    let events = f.db.collection::<EventRecord>(EVENTS);
    let key = doc! {"_id": receipt_id};
    if replay {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(accepted["processing"]["financial_status"], "held");
    } else {
        assert_eq!(status, StatusCode::CREATED);
        super::super::process_validation(f).await;
        let prior = file(STATEMENT);
        let mut coverage: Value = serde_json::from_slice(&prior).unwrap();
        coverage["revision"] = json!("2");
        coverage["statement_id"] = json!(STATEMENT_ID);
        coverage["previous_statement_digest"] = json!(digest(&prior));
        coverage["positions"][0]["sequence"] = json!("6");
        coverage["positions"][0]["digest"] = json!(payload_digest);
        coverage["facts"][0]["event_id"] = json!(CORRECTION_ID);
        coverage["facts"][0]["event_digest"] = json!(payload_digest);
        coverage["facts"][0]["evidence_revision"] = json!("2");
        let (status, _, _) = request(
            router,
            auth,
            "POST",
            super::super::COMPLETENESS_PATH,
            serde_json::to_vec(&coverage).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        super::super::process_validation(f).await;
        let validated =
            f.db.collection::<Document>(COMPLETENESS)
                .count_documents(doc! {"statement_id":STATEMENT_ID,"status":"validated"})
                .await
                .unwrap();
        assert_eq!(validated, 1);
        install_policy(f, &Value::Null).await;
        events
            .update_many(
                doc! {"_id":{"$ne":receipt_id}},
                doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(i64::MAX)}},
            )
            .await
            .unwrap();
    }

    let before = events.find_one(key.clone()).await.unwrap().unwrap();
    assert_eq!(before.validation_status, ValidationStatus::Validated);
    assert_eq!(
        before.financial_status,
        if replay {
            FinancialStatus::Held
        } else {
            FinancialStatus::Pending
        }
    );
    assert_eq!(before.next_application_fact, 0);
    let pending = wallet(f).await.pending_lago_debits;
    assert_eq!(
        pending.pico(),
        integer(&fixture.setup["predecessor"]["cumulative_pico"]).into()
    );
    verify_components(f, &before).await;
    events
        .update_one(
            key.clone(),
            doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();

    let mut config = fixture.state.config.clone();
    config.sandbox_usage.debit = true;
    config.billing_enabled = true;
    let billing = BillingService::new_with_lago(f.db.clone(), Arc::new(config), f.provider.clone());
    assert!(matches!(
        billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    let after = events.find_one(key.clone()).await.unwrap().unwrap();
    assert_eq!(after.receipt_id, receipt_id);
    assert_eq!(after.payload_digest, payload_digest);
    assert_eq!(after.validation_status, before.validation_status);
    assert_eq!(after.financial_status, FinancialStatus::Held);
    assert_eq!(after.next_application_fact, before.next_application_fact);
    assert!(!after.has_applied_facts);
    assert_eq!(wallet(f).await.pending_lago_debits, pending);
    verify_components(f, &after).await;
    let receipt_path = format!("/api/v1/billing/sandboxes/usage-receipts/{CORRECTION_ID}");
    let (status, _, response) = request(router, auth, "GET", &receipt_path, Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["receipt"]["receipt_id"], receipt_id);
    assert_eq!(response["processing"]["validation_status"], "validated");
    assert_eq!(response["processing"]["financial_status"], "held");

    if replay {
        assert_eq!(step["expected_additional_ledger_movements"], 0);
        // The inventory counts only its original custody rows.
        assert_eq!(events.delete_one(key).await.unwrap().deleted_count, 1);
        for (collection, key) in [
            (COMPLETENESS, doc! {"statement_id":STATEMENT_ID}),
            (RATES, doc! {"_id":PIN_ID}),
        ] {
            assert_eq!(
                f.db.collection::<Document>(collection)
                    .delete_one(key)
                    .await
                    .unwrap()
                    .deleted_count,
                1
            );
        }
    } else {
        assert_eq!(step["expected_result"], "event_pending");
        assert_eq!(step["expected_ledger_delta_pico"], "0");
    }
}

async fn verify_components(f: &Fixture, event: &EventRecord) {
    for name in [APPLICATIONS, FACT_HEADS, "billing_ledger"] {
        assert_eq!(
            f.db.collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1,
            "{name}"
        );
    }
    let head =
        f.db.collection::<Document>(FACT_HEADS)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        head.get_str("metric").unwrap(),
        BillingMetric::SandboxCpuMillisSeconds.as_str()
    );
    assert_eq!(head.get_i64("evidence_revision").unwrap(), 1);
    assert_eq!(
        f.db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {"event_digest":&event.payload_digest})
            .await
            .unwrap(),
        0
    );
}

use tracing::instrument::WithSubscriber;

use super::*;
use crate::services::billing::sandbox_runtime::tests::raw_finance::hold_trace::HoldTrace;
use crate::services::billing::sandbox_usage::hold::with_test_warnings;
use crate::services::{
    billing::reconcile::{RECONCILE_PASSES, run_reconcile_worker},
    job_health::Job,
    shutdown::Runtime,
};

#[tokio::test]
async fn multiple_holds_report_latest_failure() {
    let f = fixture("sandbox_fact_hold_history").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let event = event_with_minutes(&f, &stream, &[BOUNDARY, 120_000, 180_000, 240_000]);
    let bytes = submit_event(&f, &stream.producer, &event).await;
    for index in [0, 2, 3] {
        submit_fact_statement(&f, &stream, &event, &bytes, index, None).await;
    }
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let first = event_row(&f, &event).await;
    assert_eq!(first.next_application_fact, 1);
    f.db.collection::<Document>(EVENTS)
        .update_one(
            doc! {"_id":&first.receipt_id},
            doc! {"$set":{"next_application_fact":0_i64}},
        )
        .await
        .unwrap();
    let trace = HoldTrace::default();
    with_test_warnings(async {
        set_balance(&f, Credits::from_whole(-5)).await;
        assert!(stream.billing.apply_sandbox_usage().await.is_err());
        assert_eq!(
            event_row(&f, &event).await.hold_reason.as_deref(),
            Some("evidence_unproven")
        );
        assert!(stream.billing.apply_sandbox_usage().await.is_err());
        assert_eq!(
            event_row(&f, &event).await.hold_reason.as_deref(),
            Some("debit_ineligible")
        );
    })
    .with_subscriber(trace.subscriber())
    .await;
    trace.assert_attempts(&[
        (Some(1), "evidence_unproven"),
        (Some(2), "debit_ineligible"),
    ]);

    set_balance(&f, Credits::from_whole(10)).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let held = event_row(&f, &event).await;
    assert_eq!(held.financial_status, FinancialStatus::Held);
    assert_eq!(held.hold_reason.as_deref(), Some("debit_ineligible"));
    assert_eq!(
        f.db.collection::<Document>(EVENTS)
            .count_documents(doc! {"validation_status":"validated","financial_status":"held"})
            .await
            .unwrap(),
        1
    );
    let receipt = sandbox_usage::custody::receipt(&f.db, &stream.producer, &held.event_id)
        .await
        .unwrap();
    let json = serde_json::to_string(&receipt).unwrap();
    assert!(!json.contains("hold_reason") && !json.contains("fact_index"));
    submit_fact_statement(&f, &stream, &event, &bytes, 1, None).await;
    for _ in 0..2 {
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    }
    let done = event_row(&f, &event).await;
    assert_eq!(done.financial_status, FinancialStatus::Applied);
    assert!(done.hold_reason.is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn documented_order_matches_worker() {
    use super::super::super::cadence::next_pass;
    let f = fixture("sandbox_fact_worker_budget").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let refund_start = 60_000;
    let mut original = event_with_minutes(&f, &stream, &[refund_start]);
    let starts: Vec<_> = (1..=33).rev().map(|minute| minute * 60_000).collect();
    let mut corrected = event_with_minutes(&f, &stream, &starts);
    original["facts"][0]["fact_id"] = corrected["facts"][32]["fact_id"].clone();
    let bytes = submit_event(&f, &stream.producer, &original).await;
    let original_statement = submit_fact_statement(&f, &stream, &original, &bytes, 0, None).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let pending = wallet(&f).await.pending_lago_debits;
    corrected["event_id"] = json!(Uuid::new_v4().to_string());
    corrected["sequence"] = number(3);
    corrected["previous_event_digest"] = json!(digest(&bytes));
    for fact in corrected["facts"].as_array_mut().unwrap() {
        fact["evidence_revision"] = number(2);
    }
    set_cpu(&mut corrected, 32, 1_800);
    let bytes = submit_event(&f, &stream.producer, &corrected).await;
    submit_fact_statement(
        &f,
        &stream,
        &corrected,
        &bytes,
        32,
        Some(original_statement),
    )
    .await;

    let (tx, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Runtime::default();
    let worker = shutdown.spawn_worker(RECONCILE_PASSES.scope(
        tx,
        run_reconcile_worker(
            stream.billing.reconciler(),
            300,
            Job::new(true),
            shutdown.clone(),
        ),
    ));
    next_pass(&mut passes, false).await.send(()).unwrap();
    let first = next_pass(&mut passes, true).await;
    let held = event_row(&f, &corrected).await;
    assert_eq!(held.next_application_fact, 32);
    assert_eq!(held.financial_status, FinancialStatus::Held);
    assert_eq!(wallet(&f).await.pending_lago_debits, pending);
    first.send(()).unwrap();
    let second = next_pass(&mut passes, true).await;
    assert_eq!(
        wallet(&f).await.pending_lago_debits.pico(),
        pending.pico() - 2_000_000
    );
    assert_eq!(
        event_row(&f, &corrected).await.financial_status,
        FinancialStatus::Held
    );
    assert!(shutdown.begin_drain().is_some());
    second.send(()).unwrap();
    worker.await.unwrap();
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn rotation_yields_and_backs_off() {
    let f = fixture("sandbox_fact_retry_rotation").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let event = event_with_minutes(&f, &stream, &[60_000, 120_000, 180_000]);
    let bytes = submit_event(&f, &stream.producer, &event).await;
    submit_fact_statement(&f, &stream, &event, &bytes, 2, None).await;
    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    let collection = f.db.collection::<Document>(EVENTS);
    let mut peers = Vec::new();
    let mut predecessor = bytes;
    for revision in 2..=5 {
        let mut peer = stream.fact(&f, revision * 180_000);
        peer["sequence"] = number(revision + 1);
        peer["source_refs"][0]["revision"] = number(revision);
        peer["previous_event_digest"] = json!(digest(&predecessor));
        predecessor = submit_event(&f, &stream.producer, &peer).await;
        submit_fact_statement(&f, &stream, &peer, &predecessor, 0, None).await;
        let row = event_row(&f, &peer).await;
        collection
            .update_one(
                doc! {"_id":row.receipt_id},
                doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(1)}},
            )
            .await
            .unwrap();
        peers.push(peer);
    }
    assert!(stream.billing.apply_sandbox_usage().await.is_err());
    for _ in &peers {
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    }
    for peer in peers {
        assert_eq!(
            event_row(&f, &peer).await.financial_status,
            FinancialStatus::Applied
        );
    }
    assert_eq!(event_row(&f, &event).await.next_application_fact, 1);
    assert!(stream.billing.apply_sandbox_usage().await.is_err());
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(event_row(&f, &event).await.next_application_fact, 0);
    assert!(stream.billing.apply_sandbox_usage().await.is_err());
    let earliest = bson::DateTime::now().timestamp_millis() + 5_000;

    assert!(stream.billing.apply_sandbox_usage().await.is_err());
    let latest = bson::DateTime::now().timestamp_millis() + 5_000;
    let held = event_row(&f, &event).await;
    assert_eq!(held.next_application_fact, 2);
    assert!((earliest..=latest).contains(&held.next_attempt_at.timestamp_millis()));
    assert!(!stream.billing.apply_sandbox_usage().await.unwrap());
    f.db.drop().await.unwrap();
}

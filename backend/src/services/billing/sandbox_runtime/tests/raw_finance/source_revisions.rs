use super::{
    settlement_assertions::{
        FULL_QUANTITIES, HALF_QUANTITIES, Outcome, SettlementState, assert_settled,
    },
    *,
};
use crate::models::sandbox_usage::{
    StatementRecord, StatementStatus, ValidationReason,
    completeness::COLLECTION_NAME as COMPLETENESS,
    stream::{COLLECTION_NAME as STREAMS, StreamRecord},
};
use sandbox_usage::{Producer, completeness, custody, validation};

fn source_refs(revisions: std::ops::RangeInclusive<u64>) -> Value {
    Value::Array(
        revisions
            .map(|revision| {
                json!({
                    "kind": "lifecycle", "id": format!("source-fixture-{revision}"),
                    "revision": revision.to_string(), "part": "0",
                })
            })
            .collect(),
    )
}

fn statement_for(event: &Value, bytes: &[u8], revision: &str) -> Value {
    let fact = &event["facts"][0];
    let interval = json!({"start_ms": fact["start_ms"], "end_ms": fact["end_ms"]});
    let mut statement = completeness_statement(event, bytes);
    statement["minute_start_ms"] = fact["bucket_start_ms"].clone();
    statement["scope"] = interval.clone();
    statement["capture_through_ms"] = fact["end_ms"].clone();
    statement["capture_revision"] = json!(revision);
    statement["projected_revision"] = json!(revision);
    statement["positions"][0]["sequence"] = event["sequence"].clone();
    statement["facts"][0]["evidence_revision"] = fact["evidence_revision"].clone();
    statement["timeline"][0]["interval"] = interval.clone();
    statement["timeline"][0]["source_revision"] = json!(revision);
    for contribution in statement["contributions"].as_array_mut().unwrap() {
        contribution["interval"] = interval.clone();
        contribution["binding_revisions"] = json!([revision]);
    }
    statement
}

async fn submit_event(f: &Fixture, producer: &Producer, bytes: &[u8]) {
    assert!(custody::accept(&f.db, producer, bytes).await.unwrap().0);
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
}

async fn event_status(f: &Fixture, event: &Value) -> EventRecord {
    raw_event_status(
        &f.db.collection(EVENTS),
        event["event_id"].as_str().unwrap(),
    )
    .await
}

async fn submit_statement(
    f: &Fixture,
    producer: &Producer,
    statement: &Value,
    expected: StatementStatus,
) -> Vec<u8> {
    let bytes = serde_json::to_vec(statement).unwrap();
    assert!(
        completeness::accept(&f.db, producer, &bytes)
            .await
            .unwrap()
            .0
    );
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    let record =
        f.db.collection::<StatementRecord>(COMPLETENESS)
            .find_one(doc! {"statement_id": statement["statement_id"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(record.status, expected);
    bytes
}

async fn settle_prefix(f: &Fixture, producer: &Producer, billing: &BillingService) -> Value {
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    let opening_digest = digest(&opening);
    setup_epoch(f, &stream, &opening_digest).await;
    submit_event(f, producer, &opening).await;

    let mut first = allocated_v2(&f.owner, &stream, opening_digest);
    first["source_refs"] = source_refs(2..=2);
    let first_bytes = serde_json::to_vec(&first).unwrap();
    submit_event(f, producer, &first_bytes).await;
    assert_eq!(
        event_status(f, &first).await.validation_status,
        ValidationStatus::Validated
    );
    let statement = statement_for(&first, &first_bytes, "2");
    submit_statement(f, producer, &statement, StatementStatus::Validated).await;
    let before = SettlementState::capture(f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        f,
        &before,
        &first,
        0,
        "fixture-epoch",
        Outcome::Applied(HALF_QUANTITIES),
    )
    .await;

    let mut later = allocated_v2(&f.owner, &stream, digest(&first_bytes));
    later["sequence"] = json!("3");
    later["source_digest"] = json!("b".repeat(64));
    later["source_cutoff_ms"] = json!("62000");
    later["produced_at_ms"] = json!("62000");
    later["facts"][0]["bucket_start_ms"] = json!("60000");
    later["facts"][0]["start_ms"] = json!("60000");
    later["facts"][0]["end_ms"] = json!("62000");
    later
}

struct SettledUsage {
    event: Value,
    event_bytes: Vec<u8>,
    statement_bytes: Vec<u8>,
    state: SettlementState,
}

async fn settle_original(
    f: &Fixture,
    producer: &Producer,
    billing: &BillingService,
) -> SettledUsage {
    let mut event = settle_prefix(f, producer, billing).await;
    event["source_refs"] = source_refs(3..=6);
    let event_bytes = serde_json::to_vec(&event).unwrap();
    submit_event(f, producer, &event_bytes).await;
    assert_eq!(
        event_status(f, &event).await.validation_status,
        ValidationStatus::Validated
    );
    let statement = statement_for(&event, &event_bytes, "6");
    let statement_bytes =
        submit_statement(f, producer, &statement, StatementStatus::Validated).await;
    let before = SettlementState::capture(f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let state = assert_settled(
        f,
        &before,
        &event,
        0,
        "fixture-epoch",
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    SettledUsage {
        event,
        event_bytes,
        statement_bytes,
        state,
    }
}

async fn submit_correction(
    f: &Fixture,
    producer: &Producer,
    original: &SettledUsage,
    references: Value,
) -> Value {
    let mut correction = original.event.clone();
    correction["event_id"] = json!(Uuid::new_v4().to_string());
    correction["sequence"] = json!("4");
    correction["previous_event_digest"] = json!(digest(&original.event_bytes));
    correction["source_refs"] = references;
    correction["facts"][0]["evidence_revision"] = json!("2");
    correction["facts"][0]["allocation"]["cpu_millis"] = json!("1100");
    correction["facts"][0]["quantities"]["sandbox_cpu_millis_seconds"] = json!("2200");
    let bytes = serde_json::to_vec(&correction).unwrap();
    submit_event(f, producer, &bytes).await;
    assert_eq!(
        event_status(f, &correction).await.validation_status,
        ValidationStatus::Validated
    );
    let mut successor = statement_for(&correction, &bytes, "6");
    successor["revision"] = json!("2");
    successor["previous_statement_digest"] = json!(digest(&original.statement_bytes));
    submit_statement(f, producer, &successor, StatementStatus::Validated).await;
    correction
}

async fn stream_positions(f: &Fixture, event: &Value) -> (i64, i64, i64) {
    let stream =
        f.db.collection::<StreamRecord>(STREAMS)
            .find_one(doc! {"_id": event["stream_id"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
    (stream.highest, stream.custody, stream.validated)
}

#[tokio::test]
async fn raw_source_revisions_without_usage_settle_once() {
    let f = fixture("sandbox_source_revisions").await;
    let (producer, billing) = setup_authority(&f).await;
    let original = settle_original(&f, &producer, &billing).await;
    assert!(
        !custody::accept(&f.db, &producer, &original.event_bytes)
            .await
            .unwrap()
            .0
    );
    assert!(
        !completeness::accept(&f.db, &producer, &original.statement_bytes)
            .await
            .unwrap()
            .0
    );
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    original.state.assert_unchanged(&f).await;

    let correction = submit_correction(
        &f,
        &producer,
        &original,
        original.event["source_refs"].clone(),
    )
    .await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &original.state,
        &correction,
        0,
        "fixture-epoch",
        Outcome::Applied([200, 0, 0]),
    )
    .await;
    assert_eq!(stream_positions(&f, &correction).await, (4, 4, 4));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_correction_with_omitted_source_revisions_holds_without_debit() {
    let f = fixture("sandbox_correction_source_refs").await;
    let (producer, billing) = setup_authority(&f).await;
    let original = settle_original(&f, &producer, &billing).await;
    let correction = submit_correction(&f, &producer, &original, source_refs(6..=6)).await;
    let before = event_status(&f, &correction).await;
    assert_eq!(stream_positions(&f, &correction).await, (4, 4, 4));

    let error = billing.apply_sandbox_usage().await.unwrap_err();
    assert!(matches!(error, Error::PayloadConflict), "{error:?}");
    let after = event_status(&f, &correction).await;
    SettlementState::assert_receipt_held(&before, &after);
    assert_eq!(after.hold_reason.as_deref(), Some("lineage_invalid"));
    assert_eq!(after.validation_status, ValidationStatus::Validated);
    assert_eq!(stream_positions(&f, &correction).await, (4, 4, 4));
    original.state.assert_unchanged(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_omitted_source_revisions_hold_without_debit() {
    let f = fixture("sandbox_source_revision_gap").await;
    let (producer, billing) = setup_authority(&f).await;
    let mut event = settle_prefix(&f, &producer, &billing).await;
    let before = SettlementState::capture(&f).await;
    event["source_refs"] = source_refs(6..=6);
    let bytes = serde_json::to_vec(&event).unwrap();
    submit_event(&f, &producer, &bytes).await;
    let row = event_status(&f, &event).await;
    assert_eq!(row.validation_status, ValidationStatus::Pending);
    assert_eq!(row.validation_reason, Some(ValidationReason::SourceGap));
    assert_eq!(row.financial_status, FinancialStatus::Held);

    let statement = statement_for(&event, &bytes, "6");
    submit_statement(&f, &producer, &statement, StatementStatus::Pending).await;
    assert_eq!(stream_positions(&f, &event).await, (3, 3, 2));
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    before.assert_unchanged(&f).await;
    f.db.drop().await.unwrap();
}

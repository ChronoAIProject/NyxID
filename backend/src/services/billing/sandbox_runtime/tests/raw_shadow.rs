use crate::services::billing::sandbox_runtime::tests::{
    raw_custody::{ISSUER, NAMESPACE, opening_event},
    raw_finance::{
        allocated_v2, completeness_statement,
        settlement_assertions::{FULL_QUANTITIES, Outcome, SettlementState, assert_settled},
        setup_authority, setup_epoch,
    },
    *,
};
use crate::{
    models::sandbox_usage::{
        FinancialStatus, ValidationStatus,
        event::{COLLECTION_NAME as EVENTS, EventRecord},
        policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
        prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
    },
    services::billing::sandbox_usage::{self, contract::digest},
};
use serde_json::{Value, json};

#[tokio::test]
async fn shadow_correction_advances_before_a_billable_correction_and_later_fact() {
    let f = fixture("sandbox_shadow_lineage").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = submit_event(&f, &producer, &opening_event(&f.owner, &stream)).await;
    setup_epoch(&f, &stream, &digest(&opening)).await;
    f.db.collection::<Document>(POLICY_EPOCHS)
        .update_one(
            doc! {"account_ref":&f.owner},
            doc! {"$set":{"effective_at_ms":2000_i64}},
        )
        .await
        .unwrap();

    let mut original = allocated_v2(&f.owner, &stream, digest(&opening));
    original["source_refs"]
        .as_array_mut()
        .unwrap()
        .push(source(2));
    original["source_cutoff_ms"] = json!("4000");
    original["produced_at_ms"] = json!("4000");
    original["facts"][0]["fact_id"] = json!("00000000-0000-4000-8000-0000000000a1");
    let mut billable = original["facts"][0].clone();
    billable["fact_id"] = json!("00000000-0000-4000-8000-0000000000b1");
    billable["start_ms"] = json!("2000");
    billable["end_ms"] = json!("4000");
    original["facts"].as_array_mut().unwrap().push(billable);
    let original_bytes = submit_event(&f, &producer, &original).await;
    let first = two_fact_statement(&original, &original_bytes);
    let first_bytes = submit_statement(&f, &producer, &first).await;

    let before = SettlementState::capture(&f).await;
    assert!(before.floor.is_none());
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let shadow = assert_settled(&f, &before, &original, 0, "fixture-epoch", Outcome::Shadow).await;
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let debited = assert_settled(
        &f,
        &shadow,
        &original,
        1,
        "fixture-epoch",
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 25_120_000);

    f.db.collection::<Document>(POLICY_EPOCHS)
        .insert_one(doc! {
            "account_ref":&f.owner,"service_id":&f.service.id,"producer_namespace":NAMESPACE,
            "policy_epoch":"fixture-next-epoch","effective_at_ms":60_000_i64,
            "stream_fences":[{"stream_id":&stream,"sequence":1_i64,"digest":digest(&opening)}],
        })
        .await
        .unwrap();
    f.db.collection::<Document>(PREPAID_POLICIES)
        .insert_one(doc! {
            "schema_version":1,"policy_version":"fixture-next-policy","currency":"USD",
            "buffer_credits":Credits::from_whole(1),"service_id":&f.service.id,
            "effective_at_ms":60_000_i64,"revision":2_i64,
        })
        .await
        .unwrap();

    let mut correction = original.clone();
    correction["event_id"] = json!(Uuid::new_v4().to_string());
    correction["sequence"] = json!("3");
    correction["previous_event_digest"] = json!(digest(&original_bytes));
    for fact in correction["facts"].as_array_mut().unwrap() {
        fact["evidence_revision"] = json!("2");
        fact["allocation"]["cpu_millis"] = json!("1100");
        fact["quantities"]["sandbox_cpu_millis_seconds"] = json!("2200");
    }
    let corrected = submit_event(&f, &producer, &correction).await;
    let mut successor = two_fact_statement(&correction, &corrected);
    successor["revision"] = json!("2");
    successor["previous_statement_digest"] = json!(digest(&first_bytes));
    submit_statement(&f, &producer, &successor).await;

    debited.assert_unchanged(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let shadow = assert_settled(
        &f,
        &debited,
        &correction,
        0,
        "fixture-epoch",
        Outcome::Shadow,
    )
    .await;
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 25_120_000);
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &shadow,
        &correction,
        1,
        "fixture-epoch",
        Outcome::Applied([200, 0, 0]),
    )
    .await;
    let correction_id = correction["event_id"].as_str().unwrap();
    let final_event =
        f.db.collection::<EventRecord>(EVENTS)
            .find_one(doc! {"event_id":correction_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(final_event.financial_status, FinancialStatus::Applied);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 27_120_000);

    let mut later = allocated_v2(&f.owner, &stream, digest(&corrected));
    later["sequence"] = json!("4");
    later["source_refs"] = json!([source(3)]);
    later["source_cutoff_ms"] = json!("62000");
    later["produced_at_ms"] = json!("62000");
    later["facts"][0]["bucket_start_ms"] = json!("60000");
    later["facts"][0]["start_ms"] = json!("60000");
    later["facts"][0]["end_ms"] = json!("62000");
    let later_bytes = submit_event(&f, &producer, &later).await;
    let mut later_statement = completeness_statement(&later, &later_bytes);
    let interval = json!({"start_ms":"60000","end_ms":"62000"});
    later_statement["minute_start_ms"] = json!("60000");
    later_statement["scope"] = interval.clone();
    later_statement["capture_through_ms"] = json!("62000");
    later_statement["capture_revision"] = json!("3");
    later_statement["projected_revision"] = json!("3");
    later_statement["positions"][0]["sequence"] = json!("4");
    later_statement["timeline"][0]["interval"] = interval.clone();
    later_statement["timeline"][0]["source_revision"] = json!("3");
    for contribution in later_statement["contributions"].as_array_mut().unwrap() {
        contribution["interval"] = interval.clone();
        contribution["binding_revisions"] = json!(["3"]);
    }
    submit_statement(&f, &producer, &later_statement).await;

    let before = SettlementState::capture(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let applied = assert_settled(
        &f,
        &before,
        &later,
        0,
        "fixture-next-epoch",
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    assert!(
        !sandbox_usage::custody::accept(&f.db, &producer, &corrected)
            .await
            .unwrap()
            .0
    );
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    applied.assert_unchanged(&f).await;
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 52_240_000);
    assert_eq!(
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {})
            .await
            .unwrap(),
        5
    );
    f.db.drop().await.unwrap();
}

pub(super) fn source(revision: u64) -> Value {
    json!({"kind":"lifecycle","id":format!("source-fixture-{revision}"),"revision":revision.to_string(),"part":"0"})
}

pub(super) fn two_fact_statement(event: &Value, bytes: &[u8]) -> Value {
    let mut statement = completeness_statement(event, bytes);
    statement["scope"]["end_ms"] = json!("4000");
    statement["capture_through_ms"] = json!("4000");
    statement["capture_revision"] = json!("2");
    statement["projected_revision"] = json!("2");
    statement["positions"][0]["sequence"] = event["sequence"].clone();
    statement["facts"][0]["evidence_revision"] = event["facts"][0]["evidence_revision"].clone();
    let second_interval = json!({"start_ms":"2000","end_ms":"4000"});
    let mut second_slice = statement["timeline"][0].clone();
    second_slice["interval"] = second_interval.clone();
    second_slice["source_revision"] = json!("2");
    statement["timeline"]
        .as_array_mut()
        .unwrap()
        .push(second_slice);
    let mut reference = statement["facts"][0].clone();
    reference["fact_id"] = event["facts"][1]["fact_id"].clone();
    statement["facts"].as_array_mut().unwrap().push(reference);
    let contributions = statement["contributions"].as_array_mut().unwrap();
    let second_contributions = contributions.clone().into_iter().map(|mut contribution| {
        contribution["interval"] = second_interval.clone();
        contribution["binding_revisions"] = json!(["2"]);
        contribution["facts"] = json!([event["facts"][1]["fact_id"]]);
        contribution
    });
    contributions.extend(second_contributions);
    statement
}

async fn submit_event(f: &Fixture, producer: &sandbox_usage::Producer, event: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(event).unwrap();
    assert!(
        sandbox_usage::custody::accept(&f.db, producer, &bytes)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    let event_id = event["event_id"].as_str().unwrap();
    let record =
        f.db.collection::<EventRecord>(EVENTS)
            .find_one(doc! {"event_id":event_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(record.validation_status, ValidationStatus::Validated);
    bytes
}

pub(super) async fn submit_statement(
    f: &Fixture,
    producer: &sandbox_usage::Producer,
    statement: &Value,
) -> Vec<u8> {
    let bytes = serde_json::to_vec(statement).unwrap();
    assert!(
        sandbox_usage::completeness::accept(&f.db, producer, &bytes)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    bytes
}

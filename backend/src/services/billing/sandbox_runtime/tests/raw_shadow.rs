use crate::services::billing::sandbox_runtime::tests::{
    raw_custody::{ISSUER, NAMESPACE, opening_event},
    raw_finance::{allocated_v2, completeness_statement, setup_authority, setup_epoch},
    *,
};
use crate::{
    db::SCHEMA_MIGRATIONS,
    models::{
        billing_ledger::COLLECTION_NAME as LEDGER,
        sandbox_usage::{
            FactApplicationStatus, FinancialStatus, ValidationStatus,
            application::{Application, COLLECTION_NAME as APPLICATIONS},
            event::{COLLECTION_NAME as EVENTS, EventRecord},
            fact_head::{COLLECTION_NAME as FACT_HEADS, FactHead},
            policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
            prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
        },
    },
    services::billing::sandbox_usage::{self, contract::digest, fleet::FINANCIAL_FLOOR},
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

    let before = FinancialState::capture(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(FinancialState::capture(&f).await, before);
    let shadow_id = original["facts"][0]["fact_id"].as_str().unwrap();
    assert_shadow(&f, shadow_id, 1).await;
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    assert!(before.floor.is_none());
    assert!(billing.apply_sandbox_usage().await.unwrap());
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
            "buffer_credits":Credits::ZERO,"service_id":&f.service.id,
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

    let before = FinancialState::capture(&f).await;
    assert!(!before.meter.is_empty());
    assert!(!before.ledger.is_empty());
    assert!(before.floor.is_some());
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(FinancialState::capture(&f).await, before);
    assert_shadow(&f, shadow_id, 2).await;
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 25_120_000);
    assert!(billing.apply_sandbox_usage().await.unwrap());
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

    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        f.db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {
                "fact_id":later["facts"][0]["fact_id"].as_str().unwrap(),
                "policy_epoch":"fixture-next-epoch",
            })
            .await
            .unwrap(),
        3
    );
    assert!(
        !sandbox_usage::custody::accept(&f.db, &producer, &corrected)
            .await
            .unwrap()
            .0
    );
    assert!(!billing.apply_sandbox_usage().await.unwrap());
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

#[derive(Debug, PartialEq)]
struct FinancialState {
    meter: Vec<Document>,
    ledger: Vec<Document>,
    wallet: Document,
    floor: Option<Document>,
}

impl FinancialState {
    async fn capture(f: &Fixture) -> Self {
        async fn rows(db: &Database, collection: &str) -> Vec<Document> {
            use futures::TryStreamExt;

            db.collection::<Document>(collection)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap()
        }

        Self {
            meter: rows(&f.db, USAGE).await,
            ledger: rows(&f.db, LEDGER).await,
            wallet: f
                .db
                .collection::<Document>(WALLETS)
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap(),
            floor: f
                .db
                .collection::<Document>(SCHEMA_MIGRATIONS)
                .find_one(doc! {"_id":FINANCIAL_FLOOR})
                .await
                .unwrap(),
        }
    }
}

fn source(revision: u64) -> Value {
    json!({"kind":"lifecycle","id":format!("source-fixture-{revision}"),"revision":revision.to_string(),"part":"0"})
}

fn two_fact_statement(event: &Value, bytes: &[u8]) -> Value {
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

async fn submit_statement(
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

async fn assert_shadow(f: &Fixture, fact_id: &str, revision: i64) {
    use futures::TryStreamExt;
    let heads =
        f.db.collection::<FactHead>(FACT_HEADS)
            .find(doc! {"fact_id":fact_id})
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
    assert_eq!(heads.len(), 3);
    for head in heads {
        assert_eq!(head.evidence_revision, revision);
        assert_eq!(head.status, FactApplicationStatus::Shadow);
        let applied =
            f.db.collection::<Application>(APPLICATIONS)
                .find_one(doc! {"_id":head.application_id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(applied.status, FactApplicationStatus::Shadow);
        assert_eq!(applied.policy_epoch, "fixture-epoch");
        assert!(applied.target.is_none());
        assert!(applied.cumulative.is_empty());
        assert!(applied.deliveries.is_empty());
    }
}

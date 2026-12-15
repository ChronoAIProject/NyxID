use super::*;
use crate::models::{
    billing_ledger::COLLECTION_NAME as LEDGER,
    sandbox_rate_card::{COLLECTION_NAME as RATES, SandboxRateCard},
    sandbox_usage::{
        FactApplicationStatus, application::Application, fact_head::COLLECTION_NAME as FACT_HEADS,
    },
};
use futures::TryStreamExt;

mod boundary;

const FIRST_EPOCH: &str = "fixture-epoch";
const SECOND_EPOCH: &str = "second-epoch";
const FIRST_FENCE: i64 = 1;
const BOUNDARY: i64 = 61_000;
const FULL_CHARGE: i128 = 25_120_000;

struct Stream {
    id: String,
    opening_digest: String,
    producer: sandbox_usage::Producer,
    billing: BillingService,
}

impl Stream {
    async fn open(f: &Fixture) -> Self {
        let (producer, billing) = setup_authority(f).await;
        let id = Uuid::new_v4().to_string();
        let opening = opening_event(&f.owner, &id);
        let bytes = submit_event(f, &producer, &opening).await;
        Self {
            id,
            opening_digest: digest(&bytes),
            producer,
            billing,
        }
    }

    async fn first_epoch(&self, f: &Fixture) {
        setup_epoch(f, &self.id, &self.opening_digest).await;
    }

    async fn epoch(&self, f: &Fixture, effective: i64, namespace: &str, fences: Vec<Document>) {
        f.db.collection::<Document>(POLICY_EPOCHS)
            .insert_one(doc! {
                "account_ref":&f.owner, "service_id":&f.service.id,
                "producer_namespace":namespace, "policy_epoch":SECOND_EPOCH,
                "effective_at_ms":effective, "stream_fences":fences,
            })
            .await
            .unwrap();
        f.db.collection::<Document>(PREPAID_POLICIES)
            .insert_one(doc! {
                "schema_version":1, "policy_version":"second-limit", "currency":"USD",
                "buffer_credits":Credits::ZERO, "service_id":&f.service.id,
                "effective_at_ms":effective, "revision":2_i64,
            })
            .await
            .unwrap();
    }

    fn opening_fence(&self) -> Document {
        doc! {"stream_id":&self.id, "sequence":FIRST_FENCE, "digest":&self.opening_digest}
    }

    fn fact(&self, f: &Fixture, start: i64) -> Value {
        let mut event = allocated_v2(&f.owner, &self.id, self.opening_digest.clone());
        let end = start + 2_000;
        event["facts"][0]["bucket_start_ms"] = number(start.div_euclid(60_000) * 60_000);
        event["facts"][0]["start_ms"] = number(start);
        event["facts"][0]["end_ms"] = number(end);
        event["source_cutoff_ms"] = number(end);
        event["produced_at_ms"] = number(end.max(1_000));
        event
    }
}

fn number(value: i64) -> Value {
    json!(value.to_string())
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
    assert_eq!(
        event_row(f, event).await.validation_status,
        ValidationStatus::Validated
    );
    bytes
}

async fn submit_fact(
    f: &Fixture,
    stream: &Stream,
    event: &Value,
    previous_statement: Option<String>,
) -> (String, String) {
    let bytes = submit_event(f, &stream.producer, event).await;
    let fact = &event["facts"][0];
    let interval = json!({"start_ms":fact["start_ms"], "end_ms":fact["end_ms"]});
    let mut statement = completeness_statement(event, &bytes);
    statement["minute_start_ms"] = fact["bucket_start_ms"].clone();
    statement["scope"] = interval.clone();
    statement["capture_through_ms"] = fact["end_ms"].clone();
    statement["timeline"][0]["interval"] = interval.clone();
    statement["positions"][0]["sequence"] = event["sequence"].clone();
    statement["facts"][0]["evidence_revision"] = fact["evidence_revision"].clone();
    if let Some(previous) = previous_statement {
        statement["revision"] = fact["evidence_revision"].clone();
        statement["previous_statement_digest"] = json!(previous);
    }
    let source_revision = event["source_refs"][0]["revision"].clone();
    statement["capture_revision"] = source_revision.clone();
    statement["projected_revision"] = source_revision.clone();
    statement["timeline"][0]["source_revision"] = source_revision.clone();
    for contribution in statement["contributions"].as_array_mut().unwrap() {
        contribution["interval"] = interval.clone();
        contribution["binding_revisions"] = json!([source_revision]);
    }
    let statement = serde_json::to_vec(&statement).unwrap();
    assert!(
        sandbox_usage::completeness::accept(&f.db, &stream.producer, &statement)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    (digest(&bytes), digest(&statement))
}

async fn event_row(f: &Fixture, event: &Value) -> EventRecord {
    raw_event_status(
        &f.db.collection(EVENTS),
        event["event_id"].as_str().unwrap(),
    )
    .await
}

async fn set_balance(f: &Fixture, balance: Credits) {
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":balance}},
        )
        .await
        .unwrap();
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
        async fn documents(f: &Fixture, collection: &str) -> Vec<Document> {
            f.db.collection::<Document>(collection)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap()
        }
        Self {
            meter: documents(f, USAGE).await,
            ledger: documents(f, LEDGER).await,
            wallet: f
                .db
                .collection::<Document>(WALLETS)
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap(),
            floor: f
                .db
                .collection::<Document>(crate::db::SCHEMA_MIGRATIONS)
                .find_one(doc! {"_id":sandbox_usage::fleet::FINANCIAL_FLOOR})
                .await
                .unwrap(),
        }
    }
}

async fn assert_held(f: &Fixture, stream: &Stream, event: &Value) {
    let before = FinancialState::capture(f).await;
    let prior = event_row(f, event).await;
    assert!(matches!(
        stream.billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    let after = event_row(f, event).await;
    assert_eq!(after.financial_status, FinancialStatus::Held);
    assert_eq!(after.next_application_fact, prior.next_application_fact);
    assert_eq!(after.payload_digest, prior.payload_digest);
    assert_eq!(FinancialState::capture(f).await, before);
    assert!(applications(f, event).await.is_empty());
}

async fn applications(f: &Fixture, event: &Value) -> Vec<Application> {
    f.db.collection::<Application>(APPLICATIONS)
        .find(doc! {
            "fact_id":event["facts"][0]["fact_id"].as_str().unwrap(),
            "evidence_revision":event["facts"][0]["evidence_revision"].as_str().unwrap().parse::<i64>().unwrap(),
        })
        .sort(doc! {"metric":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap()
}

async fn assert_epoch(f: &Fixture, event: &Value, epoch: &str, status: FactApplicationStatus) {
    let rows = applications(f, event).await;
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row.policy_epoch, epoch);
        assert_eq!(row.status, status);
    }
}

#[tokio::test]
async fn new_raw_fact_uses_reduced_buffer_at_and_after_the_epoch_boundary() {
    let f = fixture("sandbox_new_policy_buffer").await;
    let stream = Stream::open(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    stream.first_epoch(&f).await;
    let mut predecessor = stream.opening_digest.clone();
    for (sequence, start) in [(2, BOUNDARY), (3, 120_000)] {
        let pending = Credits::from_whole(sequence - 2);
        let before = FinancialState::capture(&f).await;
        set_balance(&f, pending).await;
        let mut event = stream.fact(&f, start);
        event["sequence"] = number(sequence);
        event["previous_event_digest"] = json!(predecessor);
        event["source_refs"][0]["revision"] = number(sequence - 1);
        // The fixture rate is 10,000 picocredits per unit. Including 512
        // RAM units, this fact costs exactly one credit.
        event["facts"][0]["allocation"]["cpu_millis"] = number(49_999_744);
        event["facts"][0]["quantities"]["sandbox_cpu_millis_seconds"] = number(99_999_488);
        (predecessor, _) = submit_fact(&f, &stream, &event, None).await;
        assert_held(&f, &stream, &event).await;

        set_balance(&f, Credits::from_whole(sequence - 1)).await;
        retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
        assert_epoch(&f, &event, SECOND_EPOCH, FactApplicationStatus::Applied).await;
        assert_eq!(
            wallet(&f).await.pending_lago_debits,
            Credits::from_whole(sequence - 1)
        );
        let applied = FinancialState::capture(&f).await;
        assert_eq!(applied.meter.len(), before.meter.len() + 2);
        assert_eq!(applied.ledger.len(), before.ledger.len() + 2);
        let replay = serde_json::to_vec(&event).unwrap();
        assert!(
            !sandbox_usage::custody::accept(&f.db, &stream.producer, &replay)
                .await
                .unwrap()
                .0
        );
        assert!(!stream.billing.apply_sandbox_usage().await.unwrap());
        assert_eq!(FinancialState::capture(&f).await, applied);
        f.db.collection::<Document>(USAGE)
            .update_many(
                doc! {"lago_acked":false},
                doc! {"$set":{"updated_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        let reconcile = stream.billing.reconciler();
        assert_eq!(reconcile.push_usage_for_test().await.unwrap().pushed, 2);
        assert_eq!(reconcile.push_usage_for_test().await.unwrap().pushed, 0);
        assert_eq!(f.provider.events.lock().unwrap().len(), applied.meter.len());
        assert_eq!(FinancialState::capture(&f).await.ledger, applied.ledger);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn late_and_straddling_raw_facts_keep_the_epoch_at_fact_start() {
    let f = fixture("sandbox_historical_policy_epoch").await;
    let stream = Stream::open(&f).await;
    stream
        .epoch(&f, 121_000, NAMESPACE, vec![stream.opening_fence()])
        .await;
    stream.first_epoch(&f).await;
    set_balance(&f, Credits::ZERO).await;
    let late = stream.fact(&f, 58_000);
    let (late_digest, _) = submit_fact(&f, &stream, &late, None).await;
    let mut straddling = stream.fact(&f, 120_000);
    straddling["sequence"] = number(3);
    straddling["previous_event_digest"] = json!(late_digest);
    straddling["source_refs"][0]["revision"] = number(2);
    submit_fact(&f, &stream, &straddling, None).await;
    for (event, charge) in [(&late, FULL_CHARGE), (&straddling, 2 * FULL_CHARGE)] {
        retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
        assert_epoch(&f, event, FIRST_EPOCH, FactApplicationStatus::Applied).await;
        assert_eq!(wallet(&f).await.pending_lago_debits.pico(), charge);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_corrections_keep_the_original_epoch_prices_and_prepaid_limit() {
    let f = fixture("sandbox_correction_policy_epoch").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let event = stream.fact(&f, BOUNDARY);
    let (mut prior_event, mut prior_statement) = submit_fact(&f, &stream, &event, None).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_epoch(&f, &event, FIRST_EPOCH, FactApplicationStatus::Applied).await;
    let mut later_card =
        f.db.collection::<SandboxRateCard>(RATES)
            .find_one(doc! {"version":1_i64})
            .await
            .unwrap()
            .unwrap();
    let original_card = later_card.id.clone();
    later_card.id = Uuid::new_v4().to_string();
    later_card.version = 2;
    later_card.effective_from = bson::DateTime::from_millis(BOUNDARY).to_chrono();
    for price in &mut later_card.prices {
        price.credits_per_unit = Credits::from_pico(20_000).unwrap();
    }
    f.db.collection::<SandboxRateCard>(RATES)
        .insert_one(later_card)
        .await
        .unwrap();
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;

    set_balance(&f, Credits::from_pico(FULL_CHARGE).unwrap()).await;
    for (revision, cpu, adjustment) in [(2, 1_100, 2_000_000), (3, 900, -4_000_000)] {
        let mut correction = event.clone();
        correction["event_id"] = json!(Uuid::new_v4().to_string());
        correction["sequence"] = number(revision + 1);
        correction["previous_event_digest"] = json!(prior_event);
        correction["facts"][0]["evidence_revision"] = number(revision);
        correction["facts"][0]["allocation"]["cpu_millis"] = number(cpu);
        correction["facts"][0]["quantities"]["sandbox_cpu_millis_seconds"] = number(cpu * 2);
        let pending = wallet(&f).await.pending_lago_debits.pico();
        (prior_event, prior_statement) =
            submit_fact(&f, &stream, &correction, Some(prior_statement)).await;
        if revision == 2 {
            let key = doc! {"fact_id":event["facts"][0]["fact_id"].as_str().unwrap(),
            "metric": "sandbox_cpu_millis_seconds"};
            let heads = f.db.collection::<Document>(FACT_HEADS);
            let head = heads.find_one_and_delete(key).await.unwrap().unwrap();
            assert_held(&f, &stream, &correction).await;
            let application = doc! {"_id":head.get_str("application_id").unwrap()};
            heads.insert_one(head.clone()).await.unwrap();
            let apps = f.db.collection::<Document>(APPLICATIONS);
            apps.update_one(
                application.clone(),
                doc! {"$set":{"policy_epoch":SECOND_EPOCH}},
            )
            .await
            .unwrap();
            let id = correction["event_id"].as_str().unwrap();
            retry_raw_event(&f, id).await;
            assert_held(&f, &stream, &correction).await;
            apps.update_one(application, doc! {"$set":{"policy_epoch":FIRST_EPOCH}})
                .await
                .unwrap();
            retry_raw_event(&f, id).await;
        }
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
        let rows = applications(&f, &correction).await;
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.policy_epoch == FIRST_EPOCH));
        for priced in rows.iter().flat_map(|row| &row.cumulative) {
            assert_eq!(priced.price.rate_card_id, original_card);
            assert_eq!(priced.price.rate.pico(), 10_000);
        }
        assert_eq!(
            rows.iter().map(|row| row.deliveries.len()).sum::<usize>(),
            1
        );
        assert_eq!(
            wallet(&f).await.pending_lago_debits.pico(),
            pending + adjustment
        );
    }
    f.db.drop().await.unwrap();
}

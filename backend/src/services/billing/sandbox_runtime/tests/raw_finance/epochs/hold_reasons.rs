use super::*;
use crate::{
    models::{
        sandbox_usage::completeness::COLLECTION_NAME as STATEMENTS,
        security_replica::COLLECTION_NAME as REPLICAS,
    },
    services::{
        billing::{
            reconcile::{RECONCILE_PASSES, run_reconcile_worker},
            sandbox_runtime::tests::raw_shadow::{source, submit_statement, two_fact_statement},
            sandbox_usage::hold::{self, Reason},
        },
        job_health::Jobs,
        shutdown::Runtime,
    },
};

mod regressions;
mod warning_worker;

async fn set_fields(f: &Fixture, collection: &str, filter: Document, fields: Document) {
    let updated =
        f.db.collection::<Document>(collection)
            .update_one(filter, doc! {"$set":fields})
            .await
            .unwrap();
    assert_eq!(updated.matched_count, 1);
}

fn key(event: &Value) -> Document {
    doc! {"event_id":event["event_id"].as_str().unwrap()}
}

async fn stored(f: &Fixture, event: &Value) -> Document {
    f.db.collection::<Document>(EVENTS)
        .find_one(key(event))
        .await
        .unwrap()
        .unwrap()
}

async fn check_hold(f: &Fixture, stream: &Stream, event: &Value, reason: Reason) {
    check_hold_at(f, stream, event, reason, 0, true).await;
}

async fn check_hold_at(
    f: &Fixture,
    stream: &Stream,
    event: &Value,
    reason: Reason,
    cursor: u32,
    backs_off: bool,
) {
    retry_raw_event(f, event["event_id"].as_str().unwrap()).await;
    assert_held_at(f, stream, event, cursor).await;
    let held = stored(f, event).await;
    assert_eq!(held.get_str("hold_reason").unwrap(), reason.as_str());
    assert_eq!(
        held.get_datetime("next_attempt_at").unwrap() > &bson::DateTime::now(),
        backs_off
    );
}

#[tokio::test]
async fn hold_reasons_cover_proof_and_commit() {
    let f = fixture("sandbox_hold_reasons").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let event = stream.fact(&f, BOUNDARY);
    let (event_digest, statement_digest) = submit_fact(&f, &stream, &event, None).await;

    let epoch = doc! {"policy_epoch":SECOND_EPOCH};
    let policy = doc! {"revision":2_i64};
    let statement = doc! {"statement_digest":&statement_digest};
    let replica = doc! {"_id":"test-process"};
    for (collection, filter, invalid, restored, reason) in [
        (
            STATEMENTS,
            &statement,
            doc! {"status":"pending"},
            doc! {"status":"validated"},
            Reason::EvidenceUnproven,
        ),
        (
            PREPAID_POLICIES,
            &policy,
            doc! {"schema_version":2},
            doc! {"schema_version":1},
            Reason::PolicyUnproven,
        ),
        (
            POLICY_EPOCHS,
            &epoch,
            doc! {"stream_fences":[]},
            doc! {"stream_fences":[stream.opening_fence()]},
            Reason::StreamMissing,
        ),
        (
            POLICY_EPOCHS,
            &epoch,
            doc! {"stream_fences":[{"stream_id":Uuid::new_v4().to_string(),"sequence":1_i64,"digest":&stream.opening_digest}]},
            doc! {"stream_fences":[stream.opening_fence()]},
            Reason::StreamMissing,
        ),
        (
            POLICY_EPOCHS,
            &epoch,
            doc! {"producer_namespace":"another-producer"},
            doc! {"producer_namespace":NAMESPACE},
            Reason::NamespaceMismatch,
        ),
        (
            POLICY_EPOCHS,
            &epoch,
            doc! {"stream_fences":[{"stream_id":&stream.id,"sequence":1_i64,"digest":"b".repeat(64)}]},
            doc! {"stream_fences":[stream.opening_fence()]},
            Reason::EvidenceUnproven,
        ),
        (
            REPLICAS,
            &replica,
            doc! {"drained":false},
            doc! {"drained":true},
            Reason::FleetUnready,
        ),
    ] {
        set_fields(&f, collection, filter.clone(), invalid).await;
        check_hold(&f, &stream, &event, reason).await;
        set_fields(&f, collection, filter.clone(), restored).await;
    }

    f.provider.available.store(false, Ordering::SeqCst);
    check_hold(&f, &stream, &event, Reason::ProviderUnproven).await;
    f.provider.available.store(true, Ordering::SeqCst);
    regressions::check_tax_proof(&f, &stream, &event).await;
    set_balance(&f, Credits::from_whole(-5)).await;
    check_hold(&f, &stream, &event, Reason::DebitIneligible).await;

    set_balance(&f, Credits::from_whole(10)).await;
    let rates = f.db.collection::<Document>(RATES);
    let card = rates
        .find_one_and_delete(doc! {"version":1_i64})
        .await
        .unwrap()
        .unwrap();
    check_hold(&f, &stream, &event, Reason::ProviderUnproven).await;
    rates.insert_one(card).await.unwrap();

    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let settled = assert_settled(
        &f,
        &before,
        &event,
        0,
        SECOND_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    assert_eq!(
        event_row(&f, &event).await.financial_status,
        FinancialStatus::Applied
    );
    assert!(!stream.billing.apply_sandbox_usage().await.unwrap());
    settled.assert_unchanged(&f).await;

    let mut correction = event.clone();
    correction["event_id"] = json!(Uuid::new_v4().to_string());
    correction["sequence"] = number(3);
    correction["previous_event_digest"] = json!(event_digest);
    correction["facts"][0]["evidence_revision"] = number(2);
    correction["facts"][0]["allocation"]["cpu_millis"] = number(1_100);
    correction["facts"][0]["quantities"]["sandbox_cpu_millis_seconds"] = number(2_200);
    submit_fact(&f, &stream, &correction, Some(statement_digest)).await;

    let heads = f.db.collection::<Document>(FACT_HEADS);
    let head = heads
        .find_one_and_delete(doc! {"metric":"sandbox_cpu_millis_seconds"})
        .await
        .unwrap()
        .unwrap();
    check_hold(&f, &stream, &correction, Reason::LineageInvalid).await;
    let application_id = head.get_str("application_id").unwrap().to_owned();
    heads.insert_one(head).await.unwrap();
    regressions::check_pinned_proof(&f, &stream, &correction, &application_id).await;

    let injected = "c".repeat(64);
    let probe = EntitlementProbe::new(
        &f,
        EntitlementProof::ChangeLineage {
            application_id: application_id.clone(),
            digest: injected.clone(),
        },
    );
    let billing = BillingService::new_with_lago(f.db.clone(), stream.billing.config.clone(), probe);
    retry_raw_event(&f, correction["event_id"].as_str().unwrap()).await;
    let mut before = SettlementState::capture(&f).await;
    let predecessor = before
        .applications
        .iter_mut()
        .find(|row| row.get_str("_id").unwrap() == application_id)
        .unwrap();
    let original = predecessor.insert("completeness_digest", injected).unwrap();
    assert!(matches!(
        billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        stored(&f, &correction)
            .await
            .get_str("hold_reason")
            .unwrap(),
        "internal_retry"
    );
    before.assert_unchanged(&f).await;
    set_fields(
        &f,
        APPLICATIONS,
        doc! {"_id":application_id},
        doc! {"completeness_digest":original},
    )
    .await;
    retry_raw_event(&f, correction["event_id"].as_str().unwrap()).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &before,
        &correction,
        0,
        SECOND_EPOCH,
        Outcome::Applied([200, 0, 0]),
    )
    .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn hold_reason_keeps_latest_failure_until_completion() {
    let f = fixture("sandbox_hold_current_fact").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let mut event = stream.fact(&f, 0);
    event["source_refs"].as_array_mut().unwrap().push(source(2));
    event["source_cutoff_ms"] = number(4_000);
    event["produced_at_ms"] = number(4_000);
    event["facts"][0]["fact_id"] = json!("00000000-0000-4000-8000-0000000000a1");
    let mut second = event["facts"][0].clone();
    second["fact_id"] = json!("00000000-0000-4000-8000-0000000000b1");
    second["start_ms"] = number(2_000);
    second["end_ms"] = number(4_000);
    event["facts"].as_array_mut().unwrap().push(second);
    let bytes = submit_event(&f, &stream.producer, &event).await;
    submit_statement(&f, &stream.producer, &two_fact_statement(&event, &bytes)).await;
    let event_id = event["event_id"].as_str().unwrap();

    let epoch = doc! {"policy_epoch":FIRST_EPOCH};
    set_fields(&f, POLICY_EPOCHS, epoch.clone(), doc! {"stream_fences":[]}).await;
    let stale = event_row(&f, &event).await;
    check_hold_at(&f, &stream, &event, Reason::StreamMissing, 1, false).await;
    let first = stored(&f, &event).await;
    hold::persist(
        &f.db.collection(EVENTS),
        &stale,
        Reason::InternalRetry,
        None,
    )
    .await
    .unwrap();
    assert_eq!(stored(&f, &event).await, first);
    let receipt = sandbox_usage::custody::receipt(&f.db, &stream.producer, event_id)
        .await
        .unwrap();
    let receipt = serde_json::to_value(receipt).unwrap();
    assert!(receipt.get("hold_reason").is_none());
    assert!(receipt["receipt"].get("hold_reason").is_none());
    assert!(receipt["processing"].get("hold_reason").is_none());

    set_fields(
        &f,
        POLICY_EPOCHS,
        epoch.clone(),
        doc! {
            "producer_namespace":"different","stream_fences":[stream.opening_fence()],
        },
    )
    .await;
    check_hold(&f, &stream, &event, Reason::NamespaceMismatch).await;
    let renamed = sandbox_usage::custody::receipt(&f.db, &stream.producer, event_id)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(renamed).unwrap(), receipt);

    let mut off = (*stream.billing.config).clone();
    off.sandbox_usage.debit = false;
    let disabled = BillingService::new_with_lago(f.db.clone(), Arc::new(off), f.provider.clone());
    retry_raw_event(&f, event_id).await;
    let held = stored(&f, &event).await;
    assert!(!disabled.apply_sandbox_usage().await.unwrap());
    assert_eq!(stored(&f, &event).await, held);

    set_fields(
        &f,
        POLICY_EPOCHS,
        epoch.clone(),
        doc! {"producer_namespace":NAMESPACE},
    )
    .await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let advanced = stored(&f, &event).await;
    assert_eq!(
        advanced.get_str("hold_reason").unwrap(),
        "namespace_mismatch"
    );
    assert_eq!(advanced.get_str("financial_status").unwrap(), "held");
    assert_eq!(event_row(&f, &event).await.next_application_fact, 1);

    set_fields(&f, POLICY_EPOCHS, epoch.clone(), doc! {"stream_fences":[]}).await;
    retry_raw_event(&f, event_id).await;
    let events = f.db.collection::<Document>(EVENTS);
    events.insert_one(doc! {
        "_id":"malformed-selection","validation_status":"validated","financial_status":"pending",
        "next_attempt_at":bson::DateTime::from_millis(1),
    }).await.unwrap();
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    let jobs = Jobs::new(&stream.billing.config);
    let (tx, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Runtime::default();
    let worker = shutdown.spawn_worker(RECONCILE_PASSES.scope(
        tx,
        run_reconcile_worker(
            stream.billing.reconciler(),
            300,
            jobs.billing_reconcile.clone(),
            shutdown.clone(),
        ),
    ));
    let maintenance = super::super::cadence::next_pass(&mut passes, false).await;
    assert!(
        jobs.snapshot()["billing_reconcile"]
            .last_failure_at
            .is_none()
    );
    maintenance.send(()).unwrap();
    let acknowledge = super::super::cadence::next_pass(&mut passes, true).await;
    assert!(
        jobs.snapshot()["billing_reconcile"]
            .last_failure_at
            .is_some()
    );
    assert!(shutdown.begin_drain().is_some());
    acknowledge.send(()).unwrap();
    worker.await.unwrap();
    assert_eq!(event_row(&f, &event).await.next_application_fact, 0);
    assert_eq!(
        stored(&f, &event).await.get_str("hold_reason").unwrap(),
        "stream_missing"
    );
    assert_eq!(
        events
            .delete_one(doc! {"_id":"malformed-selection"})
            .await
            .unwrap()
            .deleted_count,
        1
    );

    set_fields(
        &f,
        POLICY_EPOCHS,
        epoch,
        doc! {"stream_fences":[stream.opening_fence()]},
    )
    .await;
    retry_raw_event(&f, event_id).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        event_row(&f, &event).await.financial_status,
        FinancialStatus::Applied
    );
    assert!(!stored(&f, &event).await.contains_key("hold_reason"));

    let mut opening = opening_event(&f.owner, &Uuid::new_v4().to_string());
    opening["schema_version"] = json!(2);
    opening["algorithm_version"] = json!("lifecycle-minute-split-v2");
    opening["sandbox_id"] = json!("empty-shadow-stream");
    submit_event(&f, &stream.producer, &opening).await;
    set_fields(
        &f,
        EVENTS,
        key(&opening),
        doc! {
            "financial_status":"held", "hold_reason":"internal_retry",
        },
    )
    .await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        event_row(&f, &opening).await.financial_status,
        FinancialStatus::Shadow
    );
    assert!(!stored(&f, &opening).await.contains_key("hold_reason"));
    before.assert_unchanged(&f).await;
    f.db.drop().await.unwrap();
}

async fn hold_counts(f: &Fixture) -> Vec<(String, i64)> {
    #[derive(serde::Deserialize)]
    struct Count {
        #[serde(rename = "_id")]
        reason: String,
        events: i64,
    }

    let guide = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/CMA_BILLING.md"
    ));
    let pipeline = guide
        .split_once("db.sandbox_usage_events_v1.aggregate(")
        .unwrap()
        .1
        .split_once(')')
        .unwrap()
        .0;
    let pipeline: Vec<Document> = serde_json::from_str(pipeline).unwrap();
    let counts: Vec<Count> =
        f.db.collection::<Document>(EVENTS)
            .aggregate(pipeline)
            .with_type::<Count>()
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
    counts
        .into_iter()
        .map(|count| (count.reason, count.events))
        .collect()
}

#[tokio::test]
async fn hold_counts_exclude_validation_holds() {
    let f = fixture("sandbox_hold_counts").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let event = stream.fact(&f, BOUNDARY);
    submit_fact(&f, &stream, &event, None).await;
    let epoch = doc! {"policy_epoch":FIRST_EPOCH};
    set_fields(&f, POLICY_EPOCHS, epoch.clone(), doc! {"stream_fences":[]}).await;
    for _ in 0..2 {
        check_hold(&f, &stream, &event, Reason::StreamMissing).await;
    }
    let fixtures = [
        doc! {"validation_status":"validated","financial_status":"held"},
        doc! {"validation_status":"pending","financial_status":"held","hold_reason":"stream_missing"},
        doc! {"validation_status":"rejected","financial_status":"held","hold_reason":"stream_missing"},
        doc! {"validation_status":"validated","financial_status":"pending","hold_reason":"stream_missing"},
    ].map(|mut row| {
        let id = Uuid::new_v4().to_string();
        row.insert("producer_namespace", NAMESPACE);
        row.insert("event_id", &id);
        row.insert("stream_id", id);
        row.insert("sequence", 1_i64);
        row
    });
    f.db.collection::<Document>(EVENTS)
        .insert_many(fixtures)
        .await
        .unwrap();
    assert_eq!(
        hold_counts(&f).await,
        vec![("stream_missing".into(), 1), ("unclassified".into(), 1)]
    );

    set_fields(
        &f,
        POLICY_EPOCHS,
        epoch,
        doc! {"stream_fences":[stream.opening_fence()]},
    )
    .await;
    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(hold_counts(&f).await, vec![("unclassified".into(), 1)]);
    f.db.drop().await.unwrap();
}

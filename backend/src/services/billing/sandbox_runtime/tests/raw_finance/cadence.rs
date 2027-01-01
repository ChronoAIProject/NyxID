use super::*;
use crate::{
    models::coordination::LEASE_COLLECTION_NAME,
    services::{
        billing::reconcile::{
            BillingReconciler, RECONCILE_LEASE, RECONCILE_PASSES, run_reconcile_worker,
        },
        job_health::Job,
        shutdown::Runtime,
    },
};
use std::time::Duration;

const FACTS: u32 = 33;
const SECOND: Duration = Duration::from_secs(1);

fn batch_evidence(f: &Fixture, stream: &str, predecessor: String) -> (Vec<u8>, Vec<u8>) {
    let mut event = allocated_v2(&f.owner, stream, predecessor);
    let mut statement = completeness_statement(&event, &[]);
    let template = event["facts"][0].clone();
    let reference = &event["source_refs"][0];
    let mut refs = Vec::new();
    let mut facts = Vec::new();
    let mut timeline = Vec::new();
    let mut contributions = Vec::new();
    for index in 1..=FACTS {
        let revision = json!(index.to_string());
        let start = json!((index * 1000).to_string());
        let end = json!(((index + 1) * 1000).to_string());
        let interval = json!({"start_ms":start, "end_ms":end});
        let mut source = reference.clone();
        source["revision"] = revision.clone();
        refs.push(source);

        let mut fact = template.clone();
        fact["fact_id"] = json!(format!("00000000-0000-4000-8000-{index:012}"));
        fact["start_ms"] = start;
        fact["end_ms"] = end;
        fact["audit_time"]["compute_uptime_ms"] = json!("1000");
        fact["quantities"]["sandbox_cpu_millis_seconds"] = json!("1000");
        fact["quantities"]["sandbox_memory_mib_seconds"] = json!("256");
        for dimension in ["cpu", "memory"] {
            fact["coverage"][dimension]["expected_binding_ms"] = json!("1000");
            fact["coverage"][dimension]["covered_binding_ms"] = json!("1000");
            let mut contribution =
                statement["contributions"][usize::from(dimension == "memory")].clone();
            contribution["interval"] = interval.clone();
            contribution["binding_revisions"] = json!([revision]);
            contribution["facts"] = json!([fact["fact_id"]]);
            contributions.push(contribution);
        }
        facts.push(fact);
        let mut slice = statement["timeline"][0].clone();
        slice["interval"] = interval;
        slice["source_revision"] = revision;
        timeline.push(slice);
    }
    let end = json!(((FACTS + 1) * 1000).to_string());
    event["facts"] = json!(facts);
    event["source_refs"] = json!(refs);
    event["source_cutoff_ms"] = end.clone();
    event["produced_at_ms"] = end.clone();
    let bytes = serde_json::to_vec(&event).unwrap();
    let event_digest = digest(&bytes);
    statement["scope"] = json!({"start_ms":"1000", "end_ms":end});
    statement["start_boundary"] = json!("epoch_start");
    statement["capture_through_ms"] = end;
    statement["capture_revision"] = json!(FACTS.to_string());
    statement["projected_revision"] = statement["capture_revision"].clone();
    statement["positions"][0]["digest"] = json!(event_digest);
    statement["facts"] = json!(
        facts
            .iter()
            .map(|fact| json!({
                "stream_id": stream, "fact_id": fact["fact_id"], "event_id": event["event_id"],
                "event_digest": event_digest, "evidence_revision": "1",
            }))
            .collect::<Vec<_>>()
    );
    statement["timeline"] = json!(timeline);
    contributions.sort_by_key(|value| value["dimension"].as_str().unwrap() == "memory");
    statement["contributions"] = json!(contributions);
    (bytes, serde_json::to_vec(&statement).unwrap())
}

#[tokio::test]
async fn raw_application_runs_multiple_bounded_batches_before_maintenance() {
    let f = fixture("sandbox_raw_cadence").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    setup_epoch(&f, &stream, &digest(&opening)).await;
    assert!(
        sandbox_usage::custody::accept(&f.db, &producer, &opening)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    let (tx, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Runtime::default();
    let worker = shutdown.spawn_worker(RECONCILE_PASSES.scope(
        tx,
        run_reconcile_worker(billing.reconciler(), 300, Job::new(true), shutdown.clone()),
    ));
    next_pass(&mut passes, false).await.send(()).unwrap();
    let idle_pass = next_pass(&mut passes, true).await;

    let (event, statement) = batch_evidence(&f, &stream, digest(&opening));
    assert!(
        sandbox_usage::custody::accept(&f.db, &producer, &event)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    assert!(
        sandbox_usage::completeness::accept(&f.db, &producer, &statement)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    let events = f.db.collection::<EventRecord>(EVENTS);
    let key = doc! {"stream_id":&stream,"sequence":2_i64};
    let pending = events.find_one(key.clone()).await.unwrap().unwrap();
    assert_eq!(pending.validation_status, ValidationStatus::Validated);
    assert_eq!(pending.financial_status, FinancialStatus::Pending);
    // An older request with the same operation must wait for maintenance.
    let ordinary = super::super::raw_delivery_classification::delivery_row(
        &wallet(&f).await,
        BillingMetric::Requests,
    );
    let rows = f.db.collection::<Document>(USAGE);
    rows.insert_one(ordinary.clone()).await.unwrap();
    let accepted_at = tokio::time::Instant::now();
    idle_pass.send(()).unwrap();
    let first_pass = next_pass(&mut passes, true).await;
    let first = events.find_one(key.clone()).await.unwrap().unwrap();
    assert_eq!(first.next_application_fact, 32);
    assert_eq!(f.provider.events.lock().unwrap().len(), 64);
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":true})
            .await
            .unwrap(),
        64
    );
    assert_eq!(
        rows.find_one(doc! {"_id":ordinary.get_str("_id").unwrap()})
            .await
            .unwrap()
            .unwrap(),
        ordinary
    );
    assert_eq!(first.financial_status, FinancialStatus::Pending);
    let exposure = wallet(&f).await.pending_lago_debits;
    assert!(exposure > Credits::ZERO);
    assert!(accepted_at.elapsed() < Duration::from_secs(120));

    first_pass.send(()).unwrap();
    let second_pass = next_pass(&mut passes, true).await;
    let complete = events.find_one(key).await.unwrap().unwrap();
    assert_eq!(complete.next_application_fact, FACTS);
    assert_eq!(f.provider.events.lock().unwrap().len(), 66);
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 66);
    rows.delete_one(doc! {"_id":ordinary.get_str("_id").unwrap()})
        .await
        .unwrap();
    assert_eq!(complete.financial_status, FinancialStatus::Applied);
    assert!(wallet(&f).await.pending_lago_debits > exposure);
    assert!(accepted_at.elapsed() < Duration::from_secs(120));
    assert!(shutdown.begin_drain().is_some());
    second_pass.send(()).unwrap();
    worker.await.unwrap();
    assert_no_active_reconcile_lease(&f).await;

    let (tx, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Runtime::default();
    let mut config = (*billing.config).clone();
    config.sandbox_usage.debit = false;
    let reconciler =
        BillingReconciler::new(f.db.clone(), Some(f.provider.clone()), Arc::new(config));
    let worker = shutdown.spawn_worker(RECONCILE_PASSES.scope(
        tx,
        run_reconcile_worker(reconciler, 300, Job::new(true), shutdown.clone()),
    ));
    next_pass(&mut passes, false).await.send(()).unwrap();
    assert!(
        tokio::time::timeout(SECOND * 2, passes.recv())
            .await
            .is_err()
    );
    assert!(shutdown.begin_drain().is_some());
    worker.await.unwrap();
    assert_no_active_reconcile_lease(&f).await;
    f.db.drop().await.unwrap();
}

// Observe each lease release before admitting the next scheduled pass. Using
// the real clock keeps MongoDB's connection monitor independent of test timing.
pub(super) async fn next_pass(
    passes: &mut tokio::sync::mpsc::UnboundedReceiver<(bool, tokio::sync::oneshot::Sender<()>)>,
    application_due: bool,
) -> tokio::sync::oneshot::Sender<()> {
    let (observed, acknowledge) = tokio::time::timeout(SECOND * 30, passes.recv())
        .await
        .expect("reconcile pass within receiver budget")
        .expect("reconcile worker remains active");
    assert_eq!(observed, application_due);
    acknowledge
}

async fn assert_no_active_reconcile_lease(f: &Fixture) {
    let active = f
        .db
        .collection::<Document>(LEASE_COLLECTION_NAME)
        .count_documents(doc! {"_id":RECONCILE_LEASE,"expires_at":{"$gt":bson::DateTime::now()}})
        .await
        .unwrap();
    assert_eq!(active, 0);
}

use super::{
    raw_custody::{ISSUER, NAMESPACE, header, opening_event, usage_fact},
    *,
};
use crate::{
    models::sandbox_usage::{
        FinancialStatus, ValidationStatus,
        application::COLLECTION_NAME as APPLICATIONS,
        event::{COLLECTION_NAME as EVENTS, EventRecord},
        policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
        prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
    },
    services::{
        billing::sandbox_usage::{self, Config, Error, contract::digest},
        security_readiness_service::{ready_test_replica, stop_test_replica},
    },
};
use serde_json::{Value, json};

mod cadence;

pub(super) fn allocated_v2(owner: &str, stream: &str, predecessor: String) -> Value {
    let mut event = header(owner, stream, 2, Some(predecessor));
    event["schema_version"] = json!(2);
    event["algorithm_version"] = json!("lifecycle-minute-split-v2");
    event["kind"] = json!("usage");
    event["source_cutoff_ms"] = json!("2000");
    event["produced_at_ms"] = json!("2000");
    let mut fact = usage_fact();
    fact["end_ms"] = json!("2000");
    fact["lifecycle_state"] = json!("active");
    fact["audit_time"]["paused_ms"] = json!("0");
    fact["audit_time"]["compute_uptime_ms"] = json!("2000");
    for dimension in ["cpu", "memory"] {
        fact["coverage"][dimension]["expected_binding_ms"] = json!("2000");
        fact["coverage"][dimension]["covered_binding_ms"] = json!("2000");
    }
    fact["quantities"]["sandbox_cpu_millis_seconds"] = json!("2000");
    fact["quantities"]["sandbox_memory_mib_seconds"] = json!("512");
    event["facts"] = json!([fact]);
    event
}

pub(super) fn completeness_statement(event: &Value, bytes: &[u8]) -> Value {
    let fact = &event["facts"][0];
    let interval = json!({"start_ms":"0","end_ms":"2000"});
    let compute = json!({"id":"runtime-fixture","generation":"1"});
    let contributions: Vec<_> = ["cpu", "memory"]
        .into_iter()
        .map(|dimension| {
            json!({
                "dimension":dimension, "resource":compute, "interval":interval, "kind":"lifecycle",
                "binding_revisions":["1"], "facts":[fact["fact_id"]], "coverage":"observed",
            })
        })
        .collect();
    let event_digest = digest(bytes);
    json!({
        "schema_version":1,"statement_id":Uuid::new_v4().to_string(),"revision":"1",
        "previous_statement_digest":null,"producer_namespace":NAMESPACE,
        "sandbox_id":event["sandbox_id"],"source_epoch":event["source_epoch"],
        "owner":event["owner_ref"],"basis":"allocated","minute_start_ms":"0","scope":interval,
        "start_boundary":"birth","end_boundary":"retirement","capture_revision":"1",
        "projected_revision":"1","capture_through_ms":"2000","measured_mapping_revision":null,
        "producer_hold":null,
        "positions":[{"basis":"allocated","stream_id":event["stream_id"],"sequence":"2","digest":event_digest}],
        "timeline":[{"interval":interval,"source_revision":"1","source_digest":event["source_digest"],
            "compute":compute,"home":null}],
        "facts":[{"stream_id":event["stream_id"],"fact_id":fact["fact_id"],"event_id":event["event_id"],
            "event_digest":event_digest,"evidence_revision":"1"}],
        "contributions":contributions,
    })
}

#[tokio::test]
async fn raw_finance_needs_coverage_and_charges_only_the_prospective_slice() {
    let f = fixture("sandbox_raw_finance").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = opening_event(&f.owner, &stream);
    let opening_bytes = serde_json::to_vec(&opening).unwrap();
    let opening_digest = digest(&opening_bytes);
    let event = allocated_v2(&f.owner, &stream, opening_digest.clone());
    let event_bytes = serde_json::to_vec(&event).unwrap();
    let event_id = event["event_id"].as_str().unwrap();

    setup_epoch(&f, &stream, &opening_digest).await;
    for bytes in [&opening_bytes, &event_bytes] {
        let (created, _) = sandbox_usage::custody::accept(&f.db, &producer, bytes)
            .await
            .unwrap();
        assert!(created);
        assert!(
            sandbox_usage::validation::process(&f.db, ISSUER)
                .await
                .unwrap()
        );
    }
    let events = f.db.collection::<EventRecord>(EVENTS);
    let row = raw_event_status(&events, event_id).await;
    assert_eq!(row.validation_status, ValidationStatus::Validated);
    assert_eq!(row.financial_status, FinancialStatus::Pending);
    let opening_id = opening["event_id"].as_str().unwrap();
    let row = raw_event_status(&events, opening_id).await;
    assert_eq!(row.validation_status, ValidationStatus::Validated);
    assert_eq!(row.financial_status, FinancialStatus::Shadow);

    assert!(matches!(
        billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    let row = events
        .find_one(doc! {"event_id":event_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.financial_status, FinancialStatus::Held);
    let initial = wallet(&f).await;
    assert_eq!(initial.pending_lago_debits, Credits::ZERO);
    let applications = f.db.collection::<Document>(APPLICATIONS);
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 0);

    let statement = serde_json::to_vec(&completeness_statement(&event, &event_bytes)).unwrap();
    let (created, _) = sandbox_usage::completeness::accept(&f.db, &producer, &statement)
        .await
        .unwrap();
    assert!(created);
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    retry_raw_event(&f, event_id).await;
    billing.apply_sandbox_usage().await.unwrap();
    billing.apply_sandbox_usage().await.unwrap();

    let row = events
        .find_one(doc! {"event_id":event_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.financial_status, FinancialStatus::Applied);
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 3);
    let settled = wallet(&f).await;
    assert_eq!(settled.balance_credits, initial.balance_credits);
    assert_eq!(settled.pending_lago_debits.pico(), 12_560_000);

    let rows = f.db.collection::<Document>(USAGE);
    let age = doc! {"$set":{
        "updated_at":bson::DateTime::from_chrono(Utc::now() - Duration::minutes(1)),
    }};
    let reconciler = billing.reconciler();
    let disabled = f.billing.reconciler();
    rows.update_many(doc! {}, age.clone()).await.unwrap();
    let ledger = f.db.collection::<Document>("billing_ledger");
    let movements = ledger.count_documents(doc! {}).await.unwrap();
    let wallet_checks = f.provider.wallet_checks.load(Ordering::SeqCst);
    let off = disabled
        .run_once_failing_for_test(&["wallet_balances"])
        .await;
    assert_eq!(off.pushed, 0);
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.provider.wallet_checks.load(Ordering::SeqCst),
        wallet_checks
    );
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":true})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        settled.pending_lago_debits
    );
    assert_eq!(ledger.count_documents(doc! {}).await.unwrap(), movements);
    rows.update_many(doc! {}, age.clone()).await.unwrap();
    f.provider.lost_ack.store(true, Ordering::SeqCst);
    let ambiguous = reconciler
        .run_once_failing_for_test(&["usage_push", "wallet_balances"])
        .await;
    assert_eq!((ambiguous.pushed, ambiguous.retried), (1, 1));
    assert_eq!(f.provider.events.lock().unwrap().len(), 2);
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        settled.pending_lago_debits
    );

    rows.update_many(doc! {}, age).await.unwrap();
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    let recovered = reconciler.run_once().await.unwrap();
    assert_eq!((recovered.pushed, recovered.retried), (1, 0));
    assert_eq!(recovered.wallet_balance_refreshes, 1);
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":true})
            .await
            .unwrap(),
        2
    );
    let effective = initial
        .balance_credits
        .checked_sub(settled.pending_lago_debits)
        .unwrap();
    let reconciled = wallet(&f).await;
    assert_eq!(reconciled.balance_credits, effective);
    assert_eq!(reconciled.pending_lago_debits, Credits::ZERO);

    let (created, _) = sandbox_usage::custody::accept(&f.db, &producer, &event_bytes)
        .await
        .unwrap();
    assert!(!created);
    billing.apply_sandbox_usage().await.unwrap();
    assert_eq!(reconciler.run_once().await.unwrap().pushed, 0);
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 3);
    assert_eq!(f.provider.events.lock().unwrap().len(), 2);
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 3);
    let replay = wallet(&f).await;
    assert_eq!(replay.balance_credits, effective);
    assert_eq!(replay.pending_lago_debits, Credits::ZERO);
    f.db.drop().await.unwrap();
}

pub(super) async fn setup_authority(f: &Fixture) -> (sandbox_usage::Producer, BillingService) {
    ready_test_replica(&f.db).await;
    stop_test_replica(&f.db).await;
    let mut config = (*f.billing.config).clone();
    config.jwt_issuer = ISSUER.into();
    config.sandbox_usage = Config::test_ingest(NAMESPACE);
    config.sandbox_usage.debit = true;
    let actor = f.producer.id();
    let jti = &f.producer.token_jti;
    let scope = sandbox_usage::WRITE_SCOPE;
    f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME)
        .update_one(doc! {"_id":actor}, doc! {"$set":{"allowed_scopes":scope}})
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
        .update_one(doc! {"jti":jti}, doc! {"$set":{"scope":scope}})
        .await
        .unwrap();
    let producer = sandbox_usage::authorize(&f.db, &config, actor, scope, jti, scope)
        .await
        .unwrap();
    let billing = BillingService::new_with_lago(f.db.clone(), Arc::new(config), f.provider.clone());
    (producer, billing)
}

pub(super) async fn setup_epoch(f: &Fixture, stream: &str, opening_digest: &str) {
    f.db.collection::<Document>(crate::models::sandbox_rate_card::COLLECTION_NAME)
        .update_one(
            doc! {"version":1},
            doc! {"$set":{"effective_from":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(POLICY_EPOCHS)
        .insert_one(doc! {
            "account_ref":&f.owner,"service_id":&f.service.id,
            "producer_namespace":NAMESPACE,"policy_epoch":"fixture-epoch",
            "effective_at_ms":1000_i64,
            "stream_fences":[{"stream_id":stream,"sequence":1_i64,"digest":opening_digest}],
        })
        .await
        .unwrap();
    f.db.collection::<Document>(PREPAID_POLICIES)
        .insert_one(doc! {
            "schema_version":1,"policy_version":"fixture-policy","currency":"USD",
            "buffer_credits":Credits::from_whole(5),"service_id":&f.service.id,
            "effective_at_ms":0_i64,"revision":1_i64,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn correction_validated_before_application_finishes_both_revisions_once() {
    let f = fixture("sandbox_correction_before_application").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    let opening_digest = digest(&opening);
    let event = allocated_v2(&f.owner, &stream, opening_digest.clone());
    let event_bytes = serde_json::to_vec(&event).unwrap();
    let first_statement = completeness_statement(&event, &event_bytes);
    let statement_bytes = serde_json::to_vec(&first_statement).unwrap();
    let mut correction = event.clone();
    correction["event_id"] = json!(Uuid::new_v4().to_string());
    correction["sequence"] = json!("3");
    correction["previous_event_digest"] = json!(digest(&event_bytes));
    correction["facts"][0]["evidence_revision"] = json!("2");
    correction["facts"][0]["allocation"]["cpu_millis"] = json!("800");
    correction["facts"][0]["quantities"]["sandbox_cpu_millis_seconds"] = json!("1600");
    let correction_bytes = serde_json::to_vec(&correction).unwrap();
    let mut successor = completeness_statement(&correction, &correction_bytes);
    successor["revision"] = json!("2");
    successor["previous_statement_digest"] = json!(digest(&statement_bytes));
    successor["positions"][0]["sequence"] = json!("3");
    successor["facts"][0]["evidence_revision"] = json!("2");
    let successor = serde_json::to_vec(&successor).unwrap();

    setup_epoch(&f, &stream, &opening_digest).await;
    for bytes in [&opening, &event_bytes, &correction_bytes] {
        assert!(
            sandbox_usage::custody::accept(&f.db, &producer, bytes)
                .await
                .unwrap()
                .0
        );
        assert!(
            sandbox_usage::validation::process(&f.db, ISSUER)
                .await
                .unwrap()
        );
    }
    for bytes in [&statement_bytes, &successor] {
        assert!(
            sandbox_usage::completeness::accept(&f.db, &producer, bytes)
                .await
                .unwrap()
                .0
        );
        assert!(
            sandbox_usage::validation::process(&f.db, ISSUER)
                .await
                .unwrap()
        );
    }
    let statements =
        f.db.collection::<Document>(crate::models::sandbox_usage::completeness::COLLECTION_NAME);
    assert_eq!(
        statements
            .count_documents(doc! {"revision":1_i64,"status":"superseded"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        statements
            .count_documents(doc! {"revision":2_i64,"status":"validated"})
            .await
            .unwrap(),
        1
    );
    let applications = f.db.collection::<Document>(APPLICATIONS);
    let ledger = f.db.collection::<Document>("billing_ledger");
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 0);
    assert_eq!(ledger.count_documents(doc! {}).await.unwrap(), 0);
    for _ in 0..2 {
        assert!(billing.apply_sandbox_usage().await.unwrap());
    }
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 6);
    assert_eq!(ledger.count_documents(doc! {}).await.unwrap(), 3);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 10_560_000);
    assert!(
        !sandbox_usage::custody::accept(&f.db, &producer, &correction_bytes)
            .await
            .unwrap()
            .0
    );
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 10_560_000);
    assert_eq!(ledger.count_documents(doc! {}).await.unwrap(), 3);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn accepted_raw_fact_waits_for_wallet_standing_and_capacity() {
    let f = fixture("sandbox_raw_debit_standing").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    let opening_digest = digest(&opening);
    let event = allocated_v2(&f.owner, &stream, opening_digest.clone());
    let bytes = serde_json::to_vec(&event).unwrap();
    let event_id = event["event_id"].as_str().unwrap();
    setup_epoch(&f, &stream, &opening_digest).await;
    for accepted in [&opening, &bytes] {
        assert!(
            sandbox_usage::custody::accept(&f.db, &producer, accepted)
                .await
                .unwrap()
                .0
        );
        assert!(
            sandbox_usage::validation::process(&f.db, ISSUER)
                .await
                .unwrap()
        );
    }
    let statement = serde_json::to_vec(&completeness_statement(&event, &bytes)).unwrap();
    sandbox_usage::completeness::accept(&f.db, &producer, &statement)
        .await
        .unwrap();
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    let events = f.db.collection::<EventRecord>(EVENTS);
    let before = raw_event_status(&events, event_id).await;
    assert_eq!(before.financial_status, FinancialStatus::Pending);

    f.db.collection::<Document>(PREPAID_POLICIES)
        .update_one(
            doc! {"service_id":&f.service.id},
            doc! {"$set":{"buffer_credits":Credits::ZERO}},
        )
        .await
        .unwrap();
    let wallets = f.db.collection::<Document>(WALLETS);
    for (suspended, state, reserved, pending) in [
        (true, "good", 0, 0),
        (false, "suspended", 0, 0),
        (false, "past_due", 0, 0),
        (false, "good", 8, 2),
    ] {
        let pending = Credits::from_whole(pending);
        wallets
            .update_one(
                doc! {"owner_id":&f.owner},
                doc! {"$set":{
                    "suspended":suspended, "collection_state":state,
                    "reserved_credits":Credits::from_whole(reserved), "pending_lago_debits":pending,
                }},
            )
            .await
            .unwrap();
        retry_raw_event(&f, event_id).await;
        assert!(matches!(
            billing.apply_sandbox_usage().await,
            Err(Error::Unavailable)
        ));
        let held = raw_event_status(&events, event_id).await;
        assert_eq!(held.financial_status, FinancialStatus::Held);
        assert_eq!(held.receipt_id, before.receipt_id);
        assert_eq!(held.payload_digest, before.payload_digest);
        assert_eq!(held.next_application_fact, 0);
        for collection in [APPLICATIONS, "billing_ledger", USAGE] {
            assert_eq!(
                f.db.collection::<Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }
        assert_eq!(wallet(&f).await.pending_lago_debits, pending);
    }

    wallets
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":Credits::from_whole(11)}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, event_id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    let settled = raw_event_status(&events, event_id).await;
    assert_eq!(settled.financial_status, FinancialStatus::Applied);
    assert_eq!(settled.receipt_id, before.receipt_id);
    assert_eq!(
        f.db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        wallet(&f).await.pending_lago_debits.pico(),
        2_000_012_560_000
    );
    f.db.drop().await.unwrap();
}

pub(super) async fn retry_raw_event(f: &Fixture, event_id: &str) {
    f.db.collection::<Document>(EVENTS)
        .update_one(
            doc! {"event_id":event_id},
            doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
}

async fn raw_event_status(
    events: &mongodb::Collection<EventRecord>,
    event_id: &str,
) -> EventRecord {
    events
        .find_one(doc! {"event_id":event_id})
        .await
        .unwrap()
        .unwrap()
}

use super::{
    raw_custody::{ISSUER, NAMESPACE, header, opening_event, usage_fact},
    *,
};
use crate::{
    db::SCHEMA_MIGRATIONS,
    models::{security_replica::COLLECTION_NAME as REPLICAS, usage_meter::UsageMeterRow},
    services::{
        billing::{
            reconcile::mark_lago_acked,
            sandbox_financial_revision::REVISION_FIELD,
            sandbox_usage::{self, Config, contract::digest, fleet},
            webhook,
        },
        security_readiness_service::{ready_test_replica, report, stop_test_replica},
    },
};
use futures::TryStreamExt;
use nyxid_core::models::sandbox_usage::{
    application::COLLECTION_NAME as APPLICATIONS, event::COLLECTION_NAME as EVENTS,
    policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
    prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
};
use serde_json::{Value, json};

async fn activate_test_fleet(db: &Database) {
    ready_test_replica(db).await;
    stop_test_replica(db).await;
    fleet::require_raw_financial_fleet(db).await.unwrap();
}

async fn retry_due(f: &Fixture) {
    f.db.collection::<Document>(EVENTS)
        .update_many(
            doc! {},
            doc! {"$set":{
                "next_attempt_at": bson::DateTime::from_millis(0),
            }},
        )
        .await
        .unwrap();
}

async fn age_deliveries(f: &Fixture) {
    f.db.collection::<Document>(USAGE)
        .update_many(
            doc! {"lago_acked":false},
            doc! {"$set":{
                "updated_at": bson::DateTime::from_chrono(Utc::now() - Duration::minutes(1)),
            }},
        )
        .await
        .unwrap();
}

async fn application_floor(db: &Database) -> Option<Document> {
    db.collection::<Document>(SCHEMA_MIGRATIONS)
        .find_one(doc! {"_id":fleet::FINANCIAL_FLOOR})
        .await
        .unwrap()
}

// This filter and branch are from dev 0104a1677d972289a3f922f0b2e9097ddcb02c5b,
// reconcile.rs:798 and :826. Keep the old predicate literal to detect overlap.
async fn old_dev_delivery_batch(db: &Database) -> Vec<UsageMeterRow> {
    let cutoff = Utc::now() - Duration::seconds(30);
    let rows: Vec<Document> = db
        .collection::<Document>(USAGE)
        .find(doc! {
            "status": "finalized",
            "released": true,
            "lago_acked": false,
            "wallet_id": { "$ne": null },
            "quantity": { "$ne": null },
            "updated_at": { "$lt": bson::DateTime::from_chrono(cutoff) },
        })
        .sort(doc! { "updated_at": 1 })
        .limit(100)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    rows.into_iter()
        .map(|row| bson::from_document(row).unwrap())
        .collect()
}

fn old_dev_locally_acks(row: &UsageMeterRow) -> bool {
    row.funding.as_ref().is_some_and(|funding| {
        funding.settled && funding.lago_billable_quantity_micros.unwrap_or_default() <= 0
    })
}

async fn old_dev_snapshot_pending(f: &Fixture, wallet: &BillingWallet) -> Credits {
    // Pinned dev webhook.rs:606–625. The provider balance in the control is unchanged.
    let clear =
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {
                "billing_owner_id": &wallet.owner_id,
                "status": "finalized",
                "wallet_id": { "$ne": null },
                "lago_acked": false,
            })
            .await
            .unwrap()
            == 0;
    if clear {
        Credits::ZERO
    } else {
        wallet.pending_lago_debits
    }
}

async fn raw_billing(f: &Fixture) -> (sandbox_usage::Producer, BillingService) {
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
    (
        producer,
        BillingService::new_with_lago(f.db.clone(), Arc::new(config), f.provider.clone()),
    )
}

fn statement(event: &Value, event_bytes: &[u8], previous: Option<&[u8]>) -> Value {
    let fact = &event["facts"][0];
    let interval = json!({"start_ms":"0","end_ms":"2000"});
    let compute = json!({"id":"runtime-fixture","generation":"1"});
    let contributions: Vec<_> = ["cpu", "memory"]
        .into_iter()
        .map(|dimension| {
            json!({
                "dimension":dimension,"resource":compute,"interval":interval,"kind":"lifecycle",
                "binding_revisions":["1"],"facts":[fact["fact_id"]],"coverage":"observed",
            })
        })
        .collect();
    let revision = fact["evidence_revision"].clone();
    let event_digest = digest(event_bytes);
    json!({
        "schema_version":1,"statement_id":Uuid::new_v4().to_string(),"revision":revision,
        "previous_statement_digest":previous.map(digest),"producer_namespace":NAMESPACE,
        "sandbox_id":event["sandbox_id"],"source_epoch":event["source_epoch"],
        "owner":event["owner_ref"],"basis":"allocated","minute_start_ms":"0","scope":interval,
        "start_boundary":"birth","end_boundary":"retirement","capture_revision":"1",
        "projected_revision":"1","capture_through_ms":"2000","measured_mapping_revision":null,
        "producer_hold":null,
        "positions":[{"basis":"allocated","stream_id":event["stream_id"],"sequence":event["sequence"],"digest":event_digest}],
        "timeline":[{"interval":interval,"source_revision":"1","source_digest":event["source_digest"],
            "compute":compute,"home":null}],
        "facts":[{"stream_id":event["stream_id"],"fact_id":fact["fact_id"],"event_id":event["event_id"],
            "event_digest":event_digest,"evidence_revision":revision}],
        "contributions":contributions,
    })
}

async fn accept_complete_fact(
    f: &Fixture,
    producer: &sandbox_usage::Producer,
    event: &[u8],
    statement: &[u8],
) {
    assert!(
        sandbox_usage::custody::accept(&f.db, producer, event)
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
        sandbox_usage::completeness::accept(&f.db, producer, statement)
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

async fn custody_with_policy(
    f: &Fixture,
    producer: &sandbox_usage::Producer,
) -> (Value, Vec<u8>, Vec<u8>) {
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    let opening_digest = digest(&opening);
    f.db.collection::<Document>(crate::models::sandbox_rate_card::COLLECTION_NAME)
        .update_one(
            doc! {"version":1},
            doc! {"$set":{"effective_from":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(POLICY_EPOCHS)
        .insert_one(doc! {
            "account_ref":&f.owner,"service_id":&f.service.id,"producer_namespace":NAMESPACE,
            "policy_epoch":"fixture-epoch","effective_at_ms":1000_i64,
            "stream_fences":[{"stream_id":&stream,"sequence":1_i64,"digest":&opening_digest}],
        })
        .await
        .unwrap();
    f.db.collection::<Document>(PREPAID_POLICIES).insert_one(doc! {
        "schema_version":1,"policy_version":"fixture-policy","currency":"USD",
        "buffer_credits":Credits::ZERO,"service_id":&f.service.id,"effective_at_ms":0_i64,"revision":1_i64,
    }).await.unwrap();
    assert!(
        sandbox_usage::custody::accept(&f.db, producer, &opening)
            .await
            .unwrap()
            .0
    );
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );

    let mut event = header(&f.owner, &stream, 2, Some(opening_digest));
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
    let event_bytes = serde_json::to_vec(&event).unwrap();
    let completion = serde_json::to_vec(&statement(&event, &event_bytes, None)).unwrap();
    accept_complete_fact(f, producer, &event_bytes, &completion).await;
    (event, event_bytes, completion)
}

#[tokio::test]
async fn raw_mixed_fleet_holds_application_until_strict_readiness_and_activation() {
    let f = fixture("raw_mixed_fleet_holds_application").await;
    let (producer, billing) = raw_billing(&f).await;
    let _ = custody_with_policy(&f, &producer).await;
    activate_test_fleet(&f.db).await;
    assert!(billing.apply_sandbox_usage().await.unwrap()); // opening record
    let replicas = f.db.collection::<Document>(REPLICAS);
    let local = replicas
        .find_one(doc! {"_id":"test-process"})
        .await
        .unwrap()
        .unwrap();
    let initial = wallet(&f).await;
    let applications = f.db.collection::<Document>(APPLICATIONS);
    let defects = [
        ("stale", doc! {"observed_at":bson::DateTime::from_millis(0)}),
        (
            "different generation",
            doc! {"generation_id":"different-generation"},
        ),
        (
            "inconsistent roster",
            doc! {"expected_replicas":["unexpected"]},
        ),
        ("old process undrained", doc! {"drained":false}),
        (
            "unsupported capability",
            doc! {"capabilities":Vec::<String>::new()},
        ),
    ];
    for (label, defect) in defects {
        replicas
            .update_one(doc! {"_id":"test-process"}, doc! {"$set":defect})
            .await
            .unwrap();
        assert_held(&f, &billing, &initial, label).await;
        replicas
            .replace_one(doc! {"_id":"test-process"}, &local)
            .await
            .unwrap();
    }
    replicas
        .delete_one(doc! {"_id":"test-process"})
        .await
        .unwrap();
    assert_held(&f, &billing, &initial, "missing executing process").await;
    replicas.insert_one(&local).await.unwrap();

    for name in ["test-backend", "undeclared-compatible", "balance-only-dev"] {
        let mut old = local.clone();
        old.insert("_id", "old-dev");
        old.insert("generation_id", "old-dev");
        old.insert("instance_name", name);
        if name == "balance-only-dev" {
            old.insert("capabilities", Vec::<String>::new());
        }
        replicas.insert_one(old).await.unwrap();
        assert_held(&f, &billing, &initial, name).await;
        replicas.delete_one(doc! {"_id":"old-dev"}).await.unwrap();
    }
    let rollout = f.db.collection::<Document>("security_rollouts");
    let filter = doc! {"capability":fleet::CAPABILITY};
    let activation = rollout.find_one_and_delete(filter).await.unwrap().unwrap();
    assert!(report(&f.db, fleet::CAPABILITY).await.unwrap().ready);
    assert_held(&f, &billing, &initial, "activation missing").await;
    rollout.insert_one(activation).await.unwrap();
    retry_due(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 3);
    assert!(application_floor(&f.db).await.is_some());
    f.db.drop().await.unwrap();
}

async fn assert_held(f: &Fixture, billing: &BillingService, initial: &BillingWallet, label: &str) {
    retry_due(f).await;
    assert!(billing.apply_sandbox_usage().await.is_err(), "{label}");
    assert_eq!(
        f.db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0,
        "{label}"
    );
    assert!(old_dev_delivery_batch(&f.db).await.is_empty(), "{label}");
    assert_eq!(
        wallet(f).await.pending_lago_debits,
        initial.pending_lago_debits,
        "{label}"
    );
    assert!(application_floor(&f.db).await.is_none(), "{label}");
}

#[tokio::test]
async fn raw_charge_crash_control_runs_pinned_dev_delivery_and_snapshot_predicates() {
    let f = fixture("raw_dev_false_ack_control").await;
    let (producer, billing) = raw_billing(&f).await;
    let _ = custody_with_policy(&f, &producer).await;
    activate_test_fleet(&f.db).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let initial = wallet(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    age_deliveries(&f).await;
    let unsettled = wallet(&f).await;
    assert!(unsettled.pending_lago_debits > Credits::ZERO);
    assert_eq!(unsettled.balance_credits, initial.balance_credits);
    let selected = old_dev_delivery_batch(&f.db).await;
    assert_eq!(selected.len(), 2);
    assert!(application_floor(&f.db).await.is_some());
    assert_eq!(
        old_dev_snapshot_pending(&f, &unsettled).await,
        unsettled.pending_lago_debits
    );

    // Simulate bypassing the release-controller refusal, on this disposable DB.
    for row in selected {
        assert!(old_dev_locally_acks(&row));
        mark_lago_acked(&f.db, &row.id).await.unwrap();
    }
    let snapshot = wallet(&f).await;
    assert_eq!(old_dev_snapshot_pending(&f, &snapshot).await, Credits::ZERO);
    // Dev never consulted the revision marker. Exercise its preserved ordinary
    // publication path with the provider's unchanged balance.
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"_id": &snapshot.id},
            doc! {"$unset": {REVISION_FIELD: ""}},
        )
        .await
        .unwrap();
    assert_eq!(
        webhook::refresh_wallet_balance(&f.db, &snapshot, initial.balance_credits)
            .await
            .unwrap()
            .unwrap()
            .balance_credits,
        initial.balance_credits,
    );
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 0);
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_mixed_version_signed_recovery_preserves_transactions_and_wallet_exposure() {
    for (cpu, memory, expected_delta) in [(800, 256, -200), (900, 356, 0)] {
        let f = fixture("raw_mixed_version_signed_recovery").await;
        let (producer, billing) = raw_billing(&f).await;
        let (mut event, event_bytes, completion) = custody_with_policy(&f, &producer).await;
        activate_test_fleet(&f.db).await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        assert!(billing.apply_sandbox_usage().await.unwrap());
        let before_correction = wallet(&f).await;
        let floor = application_floor(&f.db).await.unwrap();
        event["event_id"] = json!(Uuid::new_v4().to_string());
        event["sequence"] = json!("3");
        event["previous_event_digest"] = json!(digest(&event_bytes));
        let fact = &mut event["facts"][0];
        fact["evidence_revision"] = json!("2");
        fact["allocation"]["cpu_millis"] = json!(cpu.to_string());
        fact["allocation"]["memory_mib"] = json!(memory.to_string());
        fact["quantities"]["sandbox_cpu_millis_seconds"] = json!((2 * cpu).to_string());
        fact["quantities"]["sandbox_memory_mib_seconds"] = json!((2 * memory).to_string());
        let bytes = serde_json::to_vec(&event).unwrap();
        let corrected = serde_json::to_vec(&statement(&event, &bytes, Some(&completion))).unwrap();
        accept_complete_fact(&f, &producer, &bytes, &corrected).await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        let expected_pending =
            before_correction.pending_lago_debits.pico() + i128::from(expected_delta) * 10_000;
        assert_eq!(
            wallet(&f).await.pending_lago_debits.pico(),
            expected_pending
        );
        assert_eq!(application_floor(&f.db).await.unwrap(), floor);
        age_deliveries(&f).await;

        let old_batch = old_dev_delivery_batch(&f.db).await;
        let expected_ids: std::collections::BTreeSet<_> = old_batch
            .iter()
            .map(|row| row.transaction_id.clone())
            .collect();
        assert_eq!(old_batch.len(), if expected_delta == 0 { 4 } else { 3 });
        assert!(old_batch.iter().all(old_dev_locally_acks));
        assert!(
            old_batch
                .iter()
                .any(|row| row.quantity.is_some_and(|q| q < 0))
        );

        f.provider.lost_ack.store(true, Ordering::SeqCst);
        f.provider.balance_readback.store(true, Ordering::SeqCst);
        let reconciler = billing.reconciler();
        let ambiguous = reconciler.run_once_failing_for_test(&["usage_push"]).await;
        assert_eq!(ambiguous.retried, 1);
        assert_eq!(
            wallet(&f).await.pending_lago_debits.pico(),
            expected_pending
        );
        assert_eq!(f.provider.events.lock().unwrap().len(), expected_ids.len());
        let pending = old_dev_delivery_batch(&f.db).await;
        assert!(pending.is_empty());
        age_deliveries(&f).await;
        let retry = old_dev_delivery_batch(&f.db).await;
        assert_eq!(retry.len(), 1);
        assert!(expected_ids.contains(&retry[0].transaction_id));
        assert_eq!(reconciler.run_once().await.unwrap().pushed, 1);
        assert_eq!(
            f.provider.attempts.load(Ordering::SeqCst),
            expected_ids.len() + 1
        );
        assert_eq!(
            f.provider
                .events
                .lock()
                .unwrap()
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            expected_ids
        );
        let refreshed = wallet(&f).await;
        assert_eq!(refreshed.pending_lago_debits, Credits::ZERO);
        assert_eq!(
            refreshed.balance_credits.pico(),
            before_correction.balance_credits.pico() - expected_pending
        );
        assert_eq!(reconciler.run_once().await.unwrap().pushed, 0);
        assert_eq!(wallet(&f).await.balance_credits, refreshed.balance_credits);
        f.db.drop().await.unwrap();
    }
}

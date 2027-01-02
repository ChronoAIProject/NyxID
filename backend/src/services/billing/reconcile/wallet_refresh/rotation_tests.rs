use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use mongodb::{
    Database,
    bson::{Bson, DateTime},
};
use serde_json::json;

use super::super::{
    RECONCILE_LEASE, drain_for_test, mark_lago_acked,
    tests::{billing_enabled_config, finalized_row},
    with_drain_for_test,
};
use super::*;
use crate::{
    errors::AppError,
    models::{
        billing_ledger::COLLECTION_NAME as LEDGER,
        coordination::{CoordinationHolder, LEASE_COLLECTION_NAME},
        credits::Credits,
        security_replica::COLLECTION_NAME as REPLICAS,
        service_billing::BillingMetric,
        usage_meter::{COLLECTION_NAME as METER, UsageMeterRow},
    },
    services::{
        billing::{
            lago_client::{
                Entitlement, LagoAck, LagoError, LagoEvent, LagoUsage, OwnerProvisionInput,
            },
            sandbox_financial_revision::REVISION_FIELD,
            sandbox_usage::delivery::RAW_ORIGIN,
        },
        coordination_service::{ClusterLeaseRuntime, LeaseStore, LeaseToken},
        security_readiness_service::{ready_test_replica, stop_test_replica},
        shutdown,
    },
    test_utils::connect_transaction_test_database,
};

#[derive(Default)]
struct Provider {
    reads: Mutex<Vec<String>>,
    outages: BTreeSet<String>,
    drain_at: Mutex<Option<String>>,
}

impl Provider {
    fn reads(&self) -> Vec<String> {
        std::mem::take(&mut *self.reads.lock().unwrap())
    }

    fn drain_at(&self, number: usize) {
        *self.drain_at.lock().unwrap() = Some(id(number));
    }
}

#[async_trait::async_trait]
impl LagoApi for Provider {
    async fn wallet_balance(&self, customer: &str) -> AppResult<i64> {
        self.reads.lock().unwrap().push(customer.into());
        if self.drain_at.lock().unwrap().as_deref() == Some(customer) {
            drain_for_test();
        }
        if self.outages.contains(customer) {
            return Err(AppError::BillingProviderUnavailable(
                "fixture outage".into(),
            ));
        }
        Ok(9)
    }

    async fn current_usage(&self, customer: &str, subscription: &str) -> AppResult<LagoUsage> {
        Ok(LagoUsage {
            customer_id: customer.into(),
            subscription_id: subscription.into(),
            raw: json!({"amount_cents": 0}),
        })
    }

    async fn ensure_customer(&self, _: &OwnerProvisionInput) -> AppResult<String> {
        unreachable!()
    }

    async fn ensure_subscription(&self, _: &str, _: &str) -> AppResult<String> {
        unreachable!()
    }

    async fn record_event(&self, _: &LagoEvent) -> Result<LagoAck, LagoError> {
        unreachable!()
    }

    async fn record_events_batch(&self, _: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        unreachable!()
    }

    async fn entitlements(&self, _: &str) -> AppResult<Vec<Entitlement>> {
        unreachable!()
    }
}

fn id(number: usize) -> String {
    format!("wallet-{number:03}")
}

fn ids(numbers: impl IntoIterator<Item = usize>) -> Vec<String> {
    numbers.into_iter().map(id).collect()
}

fn wallet(number: usize) -> Document {
    let time = DateTime::from_millis(0);
    doc! {
        "_id": id(number), "owner_id": id(number), "lago_customer_id": id(number),
        "plan_kind": "prepaid", "collection_state": "good",
        "balance_credits": Credits::from_whole(9), "pending_lago_debits": Credits::ZERO,
        "reserved_credits": Credits::ZERO, "balance_synced_at": time,
        "created_at": time, "updated_at": time,
    }
}

fn runtime(instance: &str) -> ClusterLeaseRuntime {
    ClusterLeaseRuntime::new(
        CoordinationHolder {
            instance_id: instance.into(),
            generation_id: uuid::Uuid::new_v4().to_string(),
        },
        Duration::from_secs(120),
        Duration::from_secs(10),
    )
}

struct Fixture {
    db: Database,
    provider: Arc<Provider>,
    reconciler: BillingReconciler,
    runtime: ClusterLeaseRuntime,
}

impl Fixture {
    async fn new(prefix: &str, provider: Provider) -> Self {
        let db = connect_transaction_test_database(prefix).await;
        let provider = Arc::new(provider);
        let reconciler = BillingReconciler::new(
            db.clone(),
            Some(provider.clone()),
            Arc::new(billing_enabled_config()),
        );
        Self {
            db,
            provider,
            reconciler,
            runtime: runtime("wallet-rotation"),
        }
    }

    fn wallets(&self) -> Collection<Document> {
        self.db.collection(BILLING_WALLET)
    }

    fn leases(&self) -> Collection<Document> {
        self.db.collection(LEASE_COLLECTION_NAME)
    }

    async fn wallet(&self, number: usize) -> Document {
        self.wallets()
            .find_one(doc! {"_id": id(number)})
            .await
            .unwrap()
            .unwrap()
    }

    async fn checkpoint(&self) -> Document {
        self.leases()
            .find_one(doc! {"_id": RECONCILE_LEASE})
            .await
            .unwrap()
            .unwrap()
            .get_document("checkpoint")
            .unwrap()
            .clone()
    }

    async fn acquire(&self, holder: &ClusterLeaseRuntime) -> (LeaseToken, Pass) {
        let (token, checkpoint) = LeaseStore::acquire_with_checkpoint(
            &self.db,
            RECONCILE_LEASE,
            &holder.holder,
            holder.ttl,
        )
        .await
        .unwrap()
        .unwrap();
        (token, Pass::new(checkpoint))
    }

    async fn run_step(&self, pass: &mut Pass) -> ReconcileStats {
        let mut stats = ReconcileStats::default();
        with_drain_for_test(self.reconciler.refresh_wallet_balances_step(
            self.provider.as_ref(),
            &mut stats,
            pass,
        ))
        .await;
        stats
    }

    async fn pass(&self) -> AppResult<ReconcileStats> {
        let (token, mut pass) = self.acquire(&self.runtime).await;
        let stats = self.run_step(&mut pass).await;
        assert!(pass.release(&self.db, &token).await.unwrap());
        pass.result(Ok(stats))
    }
}

#[tokio::test]
async fn refresh_passes_101_raw_deferrals_with_switches_off() {
    let f = Fixture::new("wallet_rotation_deferred", Provider::default()).await;
    assert!(!f.reconciler.config.sandbox_usage.ingest && !f.reconciler.config.sandbox_usage.debit);
    let marked: Vec<_> = (0..101)
        .map(|number| {
            let mut raw = wallet(number);
            raw.insert(REVISION_FIELD, 1_i64);
            raw.insert("balance_credits", Credits::from_whole(10));
            raw.insert("pending_lago_debits", Credits::from_whole(1));
            raw
        })
        .collect();
    f.wallets()
        .insert_many(marked.iter().cloned().chain([wallet(101)]))
        .await
        .unwrap();

    let mut meter = finalized_row("rotation-raw-delivery");
    meter.metric = BillingMetric::SandboxCpuMillisSeconds;
    meter.operation = Some(RAW_ORIGIN.into());
    meter.billing_owner_id = id(0);
    meter.wallet_id = Some(id(0));
    f.db.collection::<UsageMeterRow>(METER)
        .insert_one(&meter)
        .await
        .unwrap();
    f.db.collection::<Document>(METER)
        .update_one(doc! {"_id":&meter.id}, doc! {"$set":{"raw_attempt":"open"}})
        .await
        .unwrap();
    ready_test_replica(&f.db).await;
    stop_test_replica(&f.db).await;
    f.db.collection::<Document>(REPLICAS)
        .update_one(
            doc! {"_id":"test-process"},
            doc! {"$set":{"observed_at":DateTime::from_millis(0)}},
        )
        .await
        .unwrap();

    assert_eq!(f.pass().await.unwrap().wallet_balance_refreshes, 0);
    assert_eq!(f.provider.reads(), ids(0..100));
    assert_eq!(f.pass().await.unwrap().wallet_balance_refreshes, 1);
    assert_eq!(f.provider.reads(), ids((100..102).chain(0..98)));
    let unchanged: Vec<Document> = f
        .wallets()
        .find(doc! {"_id":{"$lt":id(101)}})
        .sort(doc! {"_id":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(unchanged, marked);
    assert!(
        f.wallet(101)
            .await
            .get_datetime("balance_synced_at")
            .unwrap()
            .timestamp_millis()
            > 0
    );
    assert_eq!(
        f.db.collection::<Document>(LEDGER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );

    ready_test_replica(&f.db).await;
    assert_eq!(f.pass().await.unwrap().wallet_balance_refreshes, 99);
    assert_eq!(f.wallet(0).await, marked[0]);
    mark_lago_acked(&f.db, &meter.id).await.unwrap();
    assert_eq!(f.pass().await.unwrap().wallet_balance_refreshes, 100);
    let recovered: BillingWallet = mongodb::bson::from_document(f.wallet(0).await).unwrap();
    assert_eq!(recovered.balance_credits, Credits::from_whole(9));
    assert_eq!(recovered.pending_lago_debits, Credits::ZERO);
    assert!(recovered.balance_synced_at.timestamp_millis() > 0);
    assert_eq!(
        f.db.collection::<Document>(LEDGER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    stop_test_replica(&f.db).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn refresh_rotates_past_decode_errors_and_lago_outages() {
    let f = Fixture::new(
        "wallet_rotation_failures",
        Provider {
            outages: ids(2..101).into_iter().collect(),
            ..Default::default()
        },
    )
    .await;
    let mut inserted: Vec<_> = (0..102).map(wallet).collect();
    for row in &mut inserted[..2] {
        row.insert("plan_kind", "invalid-plan-kind");
    }
    f.wallets().insert_many(&inserted).await.unwrap();
    for (failed_units, cursor) in [(100, 99), (99, 97)] {
        let error = f.pass().await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("failing_units={failed_units}"))
        );
        let checkpoint = f.checkpoint().await;
        assert_eq!(checkpoint.get_str("wallet_after").unwrap(), id(cursor));
        let failure = checkpoint
            .get_document("failures")
            .unwrap()
            .get_document("wallet_balances")
            .unwrap();
        assert_eq!(failure.get_i64("failing_units").unwrap(), failed_units);
    }
    assert_eq!(f.provider.reads(), ids((2..102).chain(2..98)));
    let bad: Vec<Document> = f
        .wallets()
        .find(doc! {"_id":{"$lt": id(101)}})
        .sort(doc! {"_id":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(bad, inserted[..101]);
    assert!(
        f.wallet(101)
            .await
            .get_datetime("balance_synced_at")
            .unwrap()
            .timestamp_millis()
            > 0
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn refresh_wraps_without_duplicate_attempts() {
    let f = Fixture::new("wallet_rotation_wrap", Provider::default()).await;
    for count in [0, 1, 99, 100, 101, 201] {
        f.wallets().delete_many(doc! {}).await.unwrap();
        if count > 0 {
            f.wallets()
                .insert_many((0..count).map(wallet))
                .await
                .unwrap();
        }
        let mut after: Option<String> = None;
        let mut visited = BTreeSet::new();
        for _ in 0..count.div_ceil(100).max(1) {
            let page = wallet_page(&f.wallets(), after.as_deref()).await.unwrap();
            let page_ids: Vec<_> = page
                .iter()
                .map(|row| row.get_str("_id").unwrap().to_owned())
                .collect();
            assert_eq!(page_ids.len(), count.min(100));
            assert_eq!(
                page_ids.iter().collect::<BTreeSet<_>>().len(),
                page_ids.len()
            );
            visited.extend(page_ids.iter().cloned());
            after = page_ids.last().cloned();
        }
        assert_eq!(visited.into_iter().collect::<Vec<_>>(), ids(0..count));
    }
    let cursor = id(99);
    f.wallets().delete_one(doc! {"_id": &cursor}).await.unwrap();
    f.wallets().insert_one(wallet(999)).await.unwrap();
    let mut behind = wallet(500);
    behind.insert("_id", "wallet-050-new");
    f.wallets().insert_one(behind).await.unwrap();
    let after_deleted = wallet_page(&f.wallets(), Some(&cursor)).await.unwrap();
    assert_eq!(
        after_deleted
            .iter()
            .map(|row| row.get_str("_id").unwrap())
            .collect::<Vec<_>>(),
        ids(100..200)
    );
    let wrapped = wallet_page(&f.wallets(), Some(&id(199))).await.unwrap();
    let mut expected = ids([200, 999].into_iter().chain(0..97));
    expected.insert(53, "wallet-050-new".into());
    assert_eq!(
        wrapped
            .iter()
            .map(|row| row.get_str("_id").unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn refresh_cursor_survives_clean_release_drain_and_takeover() {
    let f = Fixture::new(
        "wallet_rotation_lease",
        Provider {
            outages: [id(2)].into(),
            ..Default::default()
        },
    )
    .await;
    f.wallets().insert_many((0..5).map(wallet)).await.unwrap();
    let (token, _) = f.acquire(&f.runtime).await;
    let extra = doc! {"$opaque": "retained"};
    let initial =
        doc! {"version": 1, "failures": {}, "wallet_after": 123, "future_extension": &extra};
    assert!(
        LeaseStore::store_checkpoint(&f.db, &token, Bson::Document(initial))
            .await
            .unwrap()
    );
    assert!(LeaseStore::release(&f.db, &token).await.unwrap());
    f.provider.drain_at(1);
    assert_eq!(f.pass().await.unwrap().wallet_balance_refreshes, 1);
    assert_eq!(f.provider.reads(), ids(0..2));
    let clean = f.checkpoint().await;
    assert_eq!(clean.get_str("wallet_after").unwrap(), id(0));
    assert_eq!(clean.get_document("future_extension").unwrap(), &extra);
    assert_eq!(f.wallet(1).await, wallet(1));

    let shutdown = shutdown::Runtime::default();
    f.reconciler
        .run_leased(&f.runtime, &shutdown, true)
        .await
        .unwrap();
    assert_eq!(f.checkpoint().await, clean);
    assert!(f.provider.reads().is_empty());

    let (stale, mut uncommitted) = f.acquire(&f.runtime).await;
    let peer = runtime("wallet-successor");
    f.reconciler
        .run_leased(&peer, &shutdown, false)
        .await
        .unwrap();
    assert!(f.provider.reads().is_empty(), "contenders skip wallet work");
    f.provider.drain_at(3);
    assert_eq!(
        f.run_step(&mut uncommitted).await.wallet_balance_refreshes,
        1
    );
    assert_eq!(f.provider.reads(), ids(1..4));
    assert_eq!(uncommitted.wallet_after().as_deref(), Some(id(2).as_str()));
    f.leases()
        .update_one(
            doc! {"_id":RECONCILE_LEASE},
            doc! {"$set":{"expires_at":DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert!(!uncommitted.release(&f.db, &stale).await.unwrap());
    assert_eq!(f.checkpoint().await, clean);

    let (successor, mut replay) = f.acquire(&peer).await;
    f.provider.drain_at(4);
    assert_eq!(f.run_step(&mut replay).await.wallet_balance_refreshes, 2);
    assert_eq!(f.provider.reads(), ids(1..5));
    assert!(replay.release(&f.db, &successor).await.unwrap());
    assert!(!uncommitted.release(&f.db, &stale).await.unwrap());
    assert!(replay.result(Ok(())).is_err());
    let saved = f.checkpoint().await;
    assert_eq!(saved.get_str("wallet_after").unwrap(), id(3));
    assert_eq!(saved.get_document("future_extension").unwrap(), &extra);
    assert_eq!(f.wallet(4).await, wallet(4));

    f.wallets().delete_many(doc! {}).await.unwrap();
    assert_eq!(f.pass().await.unwrap().wallet_balance_refreshes, 0);
    let empty = f.checkpoint().await;
    assert!(!empty.contains_key("wallet_after"));
    assert_eq!(empty.get_document("future_extension").unwrap(), &extra);
    f.db.drop().await.unwrap();
}

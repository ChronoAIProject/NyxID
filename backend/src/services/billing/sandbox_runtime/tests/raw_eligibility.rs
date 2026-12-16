use crate::services::billing::sandbox_runtime::tests::{
    raw_custody::{ISSUER, opening_event},
    raw_finance::{
        allocated_v2, completeness_statement, raw_event_status, retry_raw_event,
        settlement_assertions::{HALF_QUANTITIES, Outcome, SettlementState, assert_settled},
        setup_authority, setup_epoch,
    },
    *,
};
use crate::{
    models::{
        sandbox_usage::{
            FinancialStatus, application::COLLECTION_NAME as APPLICATIONS,
            event::COLLECTION_NAME as EVENTS, policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
            prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
        },
        security_replica::COLLECTION_NAME as REPLICAS,
    },
    services::{
        billing::sandbox_usage::{self, Error, contract::digest, hold::Reason},
        feature_flag_service::{
            BILLING_FLAG_KEY, CMA_SANDBOX_BILLING_FLAG_KEY, FlagTarget, set_platform_override,
        },
    },
};
use serde_json::{Value, json};

#[tokio::test]
async fn rollout_only_holds_net_debits_and_preserves_mixed_component_refunds() {
    let f = fixture("sandbox_raw_refund_eligibility").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    let opening_digest = digest(&opening);
    setup_epoch(&f, &stream, &opening_digest).await;
    accept_event(&f, &producer, &opening).await;

    let original = allocated_v2(&f.owner, &stream, opening_digest);
    let original_bytes = serde_json::to_vec(&original).unwrap();
    accept_event(&f, &producer, &original_bytes).await;
    let first = completeness_statement(&original, &original_bytes);
    let first_bytes = accept_statement(&f, &producer, &first).await;
    let original_id = original["event_id"].as_str().unwrap();

    for flag in [BILLING_FLAG_KEY, CMA_SANDBOX_BILLING_FLAG_KEY] {
        set_rollout(&f, flag, false).await;
        retry_raw_event(&f, original_id).await;
        assert!(matches!(
            billing.apply_sandbox_usage().await,
            Err(Error::Unavailable)
        ));
        assert_eq!(raw_status(&f, original_id).await, FinancialStatus::Held);
        assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
        set_rollout(&f, flag, true).await;
    }
    retry_raw_event(&f, original_id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 12_560_000);

    set_rollout(&f, BILLING_FLAG_KEY, false).await;
    set_rollout(&f, CMA_SANDBOX_BILLING_FLAG_KEY, false).await;
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"suspended":true,"collection_state":"suspended"}},
        )
        .await
        .unwrap();
    let mut refund = original.clone();
    revise_event(&mut refund, &original_bytes, 2, 1100, 100);
    let refund_bytes = serde_json::to_vec(&refund).unwrap();
    accept_event(&f, &producer, &refund_bytes).await;
    let second = corrected_statement(&refund, &refund_bytes, &first_bytes, 2);
    let second_bytes = accept_statement(&f, &producer, &second).await;
    let probe = EntitlementProbe::new(&f, EntitlementProof::Missing);
    let refund_worker =
        BillingService::new_with_lago(f.db.clone(), billing.config.clone(), probe.clone());
    assert!(refund_worker.apply_sandbox_usage().await.unwrap());
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        raw_status(&f, refund["event_id"].as_str().unwrap()).await,
        FinancialStatus::Applied
    );
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 12_000_000);
    let rows = f.db.collection::<UsageMeterRow>(USAGE);
    for adjustment in [100, -156] {
        assert_eq!(
            rows.count_documents(doc! {"quantity":adjustment})
                .await
                .unwrap(),
            1
        );
    }

    let mut net_zero = refund.clone();
    revise_event(&mut net_zero, &refund_bytes, 3, 1150, 50);
    let net_zero_bytes = serde_json::to_vec(&net_zero).unwrap();
    accept_event(&f, &producer, &net_zero_bytes).await;
    let third = corrected_statement(&net_zero, &net_zero_bytes, &second_bytes, 3);
    let third_bytes = accept_statement(&f, &producer, &third).await;
    assert!(refund_worker.apply_sandbox_usage().await.unwrap());
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 12_000_000);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 6);

    let mut debit = net_zero;
    revise_event(&mut debit, &net_zero_bytes, 4, 1150, 200);
    let debit_bytes = serde_json::to_vec(&debit).unwrap();
    accept_event(&f, &producer, &debit_bytes).await;
    let fourth = corrected_statement(&debit, &debit_bytes, &third_bytes, 4);
    accept_statement(&f, &producer, &fourth).await;
    assert!(matches!(
        billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        raw_status(&f, debit["event_id"].as_str().unwrap()).await,
        FinancialStatus::Held
    );
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 12_000_000);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 6);
    assert_eq!(
        f.db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        9
    );
    assert!(
        !sandbox_usage::custody::accept(&f.db, &producer, &refund_bytes)
            .await
            .unwrap()
            .0
    );
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    f.db.drop().await.unwrap();
}

fn revise_event(event: &mut Value, previous: &[u8], revision: u64, cpu: u64, memory: u64) {
    event["event_id"] = json!(Uuid::new_v4().to_string());
    event["sequence"] = json!((revision + 1).to_string());
    event["previous_event_digest"] = json!(digest(previous));
    let fact = &mut event["facts"][0];
    fact["evidence_revision"] = json!(revision.to_string());
    fact["allocation"]["cpu_millis"] = json!(cpu.to_string());
    fact["allocation"]["memory_mib"] = json!(memory.to_string());
    fact["quantities"]["sandbox_cpu_millis_seconds"] = json!((cpu * 2).to_string());
    fact["quantities"]["sandbox_memory_mib_seconds"] = json!((memory * 2).to_string());
}

fn corrected_statement(event: &Value, bytes: &[u8], previous: &[u8], revision: u64) -> Value {
    let mut statement = completeness_statement(event, bytes);
    statement["revision"] = json!(revision.to_string());
    statement["previous_statement_digest"] = json!(digest(previous));
    statement["positions"][0]["sequence"] = event["sequence"].clone();
    statement["facts"][0]["evidence_revision"] = json!(revision.to_string());
    statement
}

async fn accept_event(f: &Fixture, producer: &sandbox_usage::Producer, bytes: &[u8]) {
    assert!(
        sandbox_usage::custody::accept(&f.db, producer, bytes)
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

async fn accept_statement(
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

async fn raw_status(f: &Fixture, event_id: &str) -> FinancialStatus {
    raw_event_status(&f.db.collection(EVENTS), event_id)
        .await
        .financial_status
}

async fn set_rollout(f: &Fixture, flag: &str, enabled: bool) {
    set_platform_override(
        &f.db,
        flag,
        &FlagTarget::User(f.owner.clone()),
        enabled,
        &f.owner,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn missing_entitlement_or_changed_local_proof_holds_a_debit() {
    let f = fixture("sandbox_raw_provider_eligibility").await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    let opening_digest = digest(&opening);
    setup_epoch(&f, &stream, &opening_digest).await;
    accept_event(&f, &producer, &opening).await;
    let event = allocated_v2(&f.owner, &stream, opening_digest);
    let bytes = serde_json::to_vec(&event).unwrap();
    accept_event(&f, &producer, &bytes).await;
    accept_statement(&f, &producer, &completeness_statement(&event, &bytes)).await;
    let event_id = event["event_id"].as_str().unwrap();

    for (entitlement, reason) in [
        (EntitlementProof::Missing, Reason::DebitIneligible),
        (EntitlementProof::TimedOut, Reason::ProviderUnproven),
        (EntitlementProof::FleetUndrained, Reason::FleetUnready),
        (
            EntitlementProof::DisableRollout(BILLING_FLAG_KEY),
            Reason::DebitIneligible,
        ),
        (
            EntitlementProof::DisableRollout(CMA_SANDBOX_BILLING_FLAG_KEY),
            Reason::DebitIneligible,
        ),
        (
            EntitlementProof::ReplacePrepaidPolicy,
            Reason::InternalRetry,
        ),
        (
            EntitlementProof::InsertApplicableEpoch,
            Reason::InternalRetry,
        ),
        (
            EntitlementProof::SuspendBeforeCommit,
            Reason::DebitIneligible,
        ),
    ] {
        f.db.collection::<Document>(REPLICAS)
            .update_one(doc! {"_id":"test-process"}, doc! {"$set":{"drained":true}})
            .await
            .unwrap();
        let probe = EntitlementProbe::new(&f, entitlement.clone());
        let worker =
            BillingService::new_with_lago(f.db.clone(), billing.config.clone(), probe.clone());
        retry_raw_event(&f, event_id).await;
        let mut before = SettlementState::capture(&f).await;
        let prior = raw_event_status(&f.db.collection(EVENTS), event_id).await;
        assert!(matches!(
            worker.apply_sandbox_usage().await,
            Err(Error::Unavailable)
        ));
        let held = raw_event_status(&f.db.collection(EVENTS), event_id).await;
        SettlementState::assert_receipt_held(&prior, &held);
        assert_eq!(held.hold_reason.as_deref(), Some(reason.as_str()));
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        if matches!(entitlement, EntitlementProof::SuspendBeforeCommit) {
            before.wallet.insert("suspended", true);
        }
        before.assert_unchanged(&f).await;
        if let EntitlementProof::DisableRollout(flag) = entitlement {
            set_rollout(&f, flag, true).await;
        }
        if let EntitlementProof::InsertApplicableEpoch = entitlement {
            f.db.collection::<Document>(POLICY_EPOCHS)
                .delete_one(doc! {"policy_epoch":"concurrent-epoch"})
                .await
                .unwrap();
        }
    }
    assert!(wallet(&f).await.is_suspended());
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"suspended":false}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, event_id).await;
    let before = SettlementState::capture(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(raw_status(&f, event_id).await, FinancialStatus::Applied);
    assert_settled(
        &f,
        &before,
        &event,
        0,
        "fixture-epoch",
        Outcome::Applied(HALF_QUANTITIES),
    )
    .await;
    f.db.drop().await.unwrap();
}

#[derive(Clone)]
pub(super) enum EntitlementProof {
    Missing,
    TimedOut,
    WaitForCommit {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    },
    FleetUndrained,
    DisableRollout(&'static str),
    ReplacePrepaidPolicy,
    InsertApplicableEpoch,
    ChangeLineage {
        application_id: String,
        digest: String,
    },
    SuspendBeforeCommit,
}

pub(super) struct EntitlementProbe {
    provider: Arc<Provider>,
    calls: AtomicUsize,
    db: Database,
    entitlement: EntitlementProof,
}

impl EntitlementProbe {
    pub(super) fn new(f: &Fixture, entitlement: EntitlementProof) -> Arc<Self> {
        Arc::new(Self {
            provider: f.provider.clone(),
            calls: AtomicUsize::new(0),
            db: f.db.clone(),
            entitlement,
        })
    }
}

#[async_trait]
impl LagoApi for EntitlementProbe {
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
        self.provider.ensure_customer(owner).await
    }

    async fn ensure_subscription(&self, customer: &str, plan: &str) -> AppResult<String> {
        self.provider.ensure_subscription(customer, plan).await
    }

    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
        self.provider.record_event(event).await
    }

    async fn record_events_batch(&self, events: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        self.provider.record_events_batch(events).await
    }

    async fn current_usage(&self, customer: &str, subscription: &str) -> AppResult<LagoUsage> {
        self.provider.current_usage(customer, subscription).await
    }

    async fn wallet_balance(&self, customer: &str) -> AppResult<i64> {
        self.provider.wallet_balance(customer).await
    }

    async fn tax_config(&self, customer: &str, subscription: &str) -> AppResult<LagoTaxConfig> {
        self.provider.tax_config(customer, subscription).await
    }

    async fn sandbox_subscription(
        &self,
        subscription: &str,
        metric_codes: &[String],
    ) -> AppResult<SandboxProviderSnapshot> {
        self.provider
            .sandbox_subscription(subscription, metric_codes)
            .await
    }

    async fn verify_sandbox_wallet(&self, customer: &str, wallet_id: &str) -> AppResult<()> {
        self.provider
            .verify_sandbox_wallet(customer, wallet_id)
            .await
    }

    async fn entitlements(&self, subscription: &str) -> AppResult<Vec<Entitlement>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.entitlement {
            EntitlementProof::Missing => Ok(Vec::new()),
            EntitlementProof::TimedOut => std::future::pending().await,
            EntitlementProof::WaitForCommit { entered, release } => {
                entered.notify_one();
                release.notified().await;
                self.provider.entitlements(subscription).await
            }
            EntitlementProof::FleetUndrained => {
                let entitlement = self.provider.entitlements(subscription).await?;
                let changed = self
                    .db
                    .collection::<Document>(REPLICAS)
                    .update_one(doc! {"_id":"test-process"}, doc! {"$set":{"drained":false}})
                    .await?;
                assert_eq!(changed.modified_count, 1);
                Ok(entitlement)
            }
            EntitlementProof::DisableRollout(flag) => {
                let entitlement = self.provider.entitlements(subscription).await?;
                let owner = &self.provider.owner;
                set_platform_override(
                    &self.db,
                    flag,
                    &FlagTarget::User(owner.clone()),
                    false,
                    owner,
                )
                .await?;
                Ok(entitlement)
            }
            EntitlementProof::ReplacePrepaidPolicy => {
                let entitlement = self.provider.entitlements(subscription).await?;
                let changed = self
                    .db
                    .collection::<Document>(PREPAID_POLICIES)
                    .update_one(doc! {"revision":1_i64}, doc! {"$set":{"revision":2_i64}})
                    .await?;
                assert_eq!(changed.modified_count, 1);
                Ok(entitlement)
            }
            EntitlementProof::InsertApplicableEpoch => {
                let entitlement = self.provider.entitlements(subscription).await?;
                let epochs = self.db.collection::<Document>(POLICY_EPOCHS);
                let mut epoch = epochs
                    .find_one(
                        doc! {"account_ref":&self.provider.owner,"policy_epoch":"fixture-epoch"},
                    )
                    .await?
                    .expect("existing epoch");
                epoch.remove("_id");
                epoch.insert("effective_at_ms", 0_i64);
                epoch.insert("policy_epoch", "concurrent-epoch");
                epochs.insert_one(epoch).await?;
                Ok(entitlement)
            }
            EntitlementProof::ChangeLineage {
                application_id,
                digest,
            } => {
                let entitlement = self.provider.entitlements(subscription).await?;
                let changed = self
                    .db
                    .collection::<Document>(APPLICATIONS)
                    .update_one(
                        doc! {"_id":application_id},
                        doc! {"$set":{"completeness_digest":digest}},
                    )
                    .await?;
                assert_eq!(changed.modified_count, 1);
                Ok(entitlement)
            }
            EntitlementProof::SuspendBeforeCommit => {
                let entitlement = self.provider.entitlements(subscription).await?;
                self.db
                    .collection::<Document>(WALLETS)
                    .update_one(
                        doc! {"owner_id":&self.provider.owner},
                        doc! {"$set":{"suspended":true}},
                    )
                    .await?;
                Ok(entitlement)
            }
        }
    }
}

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

mod recovery;
mod returns;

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
    let grants = f.db.collection::<Document>("credit_grants");
    let mut other = gift(&f, Credits::from_whole(1));
    other.insert(
        "scope",
        doc! {"all_services":false,"service_ids":["other"],"service_slugs":["other"]},
    );
    grants.insert_one(other).await.unwrap();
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

    grants
        .update_one(
            doc! {"_id":"gift"},
            doc! {"$set":{
                "scope.all_services":true,
                "service_limits.0.limit":Credits::from_micros(1),
                "service_limits.0.consumed":Credits::from_micros(1),
            }},
        )
        .await
        .unwrap();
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

#[tokio::test]
async fn wallet_adjustment_preserves_the_original_gift_share() {
    let f = fixture("sandbox_wallet_adjustment").await;
    let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
    let grants = f.db.collection::<Document>("credit_grants");
    grants
        .insert_one(gift(&f, Credits::from_micros(1)))
        .await
        .unwrap();
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let before = grants.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 11_560_000);
    set_rollout(&f, CMA_SANDBOX_BILLING_FLAG_KEY, false).await;
    revise_event(&mut event, &bytes, 2, 1100, 100);
    let correction = serde_json::to_vec(&event).unwrap();
    accept_event(&f, &producer, &correction).await;
    accept_statement(
        &f,
        &producer,
        &corrected_statement(&event, &correction, &statement, 2),
    )
    .await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(grants.find_one(doc! {}).await.unwrap().unwrap(), before);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 11_000_000);
    f.db.drop().await.unwrap();
}

fn revise_event(event: &mut Value, previous: &[u8], revision: u64, cpu: u64, memory: u64) {
    event["event_id"] = json!(Uuid::new_v4().to_string());
    event["sequence"] = json!((revision + 1).to_string());
    event["previous_event_digest"] = json!(digest(previous));
    event["facts"][0]["evidence_revision"] = json!(revision.to_string());
    set_allocation(event, cpu, memory);
}

fn set_allocation(event: &mut Value, cpu: u64, memory: u64) {
    let fact = &mut event["facts"][0];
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

fn gift(f: &Fixture, limit: Credits) -> Document {
    let now = bson::DateTime::now();
    doc! {
        "_id":"gift","batch_id":"fixture","recipient_user_id":&f.owner,"target_kind":"selected_users",
        "amount_credits":1_i64,"amount":Credits::from_whole(1),"remaining":Credits::from_whole(1),"reserved":Credits::ZERO,
        "scope":{"all_services":true,"service_ids":[],"service_slugs":[]},
        "service_limits":[{"key":"cap","service_ids":[&f.service.id],"service_slugs":["cma"],
            "limit":limit,"consumed":Credits::ZERO,"reserved":Credits::ZERO}],
        "status":"active","issued_ledgered_at":now,"granted_by":"admin","created_at":now,"updated_at":now,
    }
}

pub(super) async fn ready_fact(
    f: &Fixture,
) -> (
    sandbox_usage::Producer,
    BillingService,
    Value,
    Vec<u8>,
    Vec<u8>,
) {
    ready_fact_with_allocation(f, 1000, 256).await
}

async fn ready_fact_with_allocation(
    f: &Fixture,
    cpu: u64,
    memory: u64,
) -> (
    sandbox_usage::Producer,
    BillingService,
    Value,
    Vec<u8>,
    Vec<u8>,
) {
    let (producer, billing) = setup_authority(f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    setup_epoch(f, &stream, &digest(&opening)).await;
    accept_event(f, &producer, &opening).await;
    let mut event = allocated_v2(&f.owner, &stream, digest(&opening));
    set_allocation(&mut event, cpu, memory);
    let bytes = serde_json::to_vec(&event).unwrap();
    accept_event(f, &producer, &bytes).await;
    let statement = accept_statement(f, &producer, &completeness_statement(&event, &bytes)).await;
    (producer, billing, event, bytes, statement)
}

#[tokio::test]
async fn decreases_use_the_original_policy_and_increases_require_selection() {
    let f = fixture("sandbox_priced_return").await;
    let (producer, billing, mut event, mut bytes, mut statement) = ready_fact(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let settings =
        f.db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME);
    let policies = f.db.collection::<Document>(PREPAID_POLICIES);
    let mut current = policies.find_one(doc! {}).await.unwrap().unwrap();
    current.remove("_id");
    current.insert("effective_at_ms", 2_000_i64);
    current.insert("policy_version", "later");
    current.insert("revision", 2_i64);
    current.insert("buffer_credits", Credits::from_whole(1));
    policies.insert_one(current).await.unwrap();
    settings
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$unset":{"fixture_payer":""}},
        )
        .await
        .unwrap();
    for (revision, cpu) in [(2, 1000), (3, 800), (4, 900), (5, 800)] {
        if revision == 5 {
            settings
                .update_one(
                    doc! {"_id":&f.service.id},
                    doc! {"$set":{"standing_low_limit_credits":Credits::from_whole(1)}},
                )
                .await
                .unwrap();
        }
        revise_event(&mut event, &bytes, revision, cpu, 256);
        bytes = serde_json::to_vec(&event).unwrap();
        accept_event(&f, &producer, &bytes).await;
        statement = accept_statement(
            &f,
            &producer,
            &corrected_statement(&event, &bytes, &statement, revision),
        )
        .await;
        let id = event["event_id"].as_str().unwrap();
        if revision == 4 {
            for limit in [1, 5] {
                assert!(billing.apply_sandbox_usage().await.is_err());
                let held = raw_event_status(&f.db.collection(EVENTS), id).await;
                assert_eq!(held.financial_status, FinancialStatus::Held);
                assert_eq!(held.hold_reason.as_deref(), Some("policy_unproven"));
                assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 10_560_000);
                settings
                    .update_one(
                        doc! {"_id":&f.service.id},
                        doc! {"$set":{"fixture_payer":&f.owner,"standing_low_limit_credits":Credits::from_whole(limit)}},
                    )
                    .await
                    .unwrap();
                retry_raw_event(&f, id).await;
            }
        }
        assert!(billing.apply_sandbox_usage().await.unwrap());
        assert_eq!(raw_status(&f, id).await, FinancialStatus::Applied);
        if revision == 2 {
            assert_eq!(
                f.db.collection::<Document>(APPLICATIONS)
                    .count_documents(doc! {"evidence_revision":2_i64,"deliveries":{"$size":0}})
                    .await
                    .unwrap(),
                3
            );
            for collection in [USAGE, "billing_ledger"] {
                assert_eq!(
                    f.db.collection::<Document>(collection)
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    2
                );
            }
        }
        assert_eq!(
            wallet(&f).await.pending_lago_debits.pico(),
            i128::from(cpu) * 10_000 + 2_560_000
        );
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn gift_race_split_replay_and_fractional_refund() {
    use crate::models::credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant};
    let f = fixture("sandbox_split_race").await;
    let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let probe = EntitlementProbe::new(
        &f,
        EntitlementProof::WaitForCommit {
            entered: entered.clone(),
            release: release.clone(),
        },
    );
    let worker = BillingService::new_with_lago(f.db.clone(), billing.config.clone(), probe);
    let cap = Credits::from_pico(9_995_000).unwrap();
    let add_gift = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
            .await
            .unwrap();
        f.db.collection::<Document>(GRANTS)
            .insert_one(gift(&f, cap))
            .await
            .unwrap();
        release.notify_one();
    };
    let (settled, ()) = tokio::join!(worker.apply_sandbox_usage(), add_gift);
    assert!(settled.unwrap());
    let grants = f.db.collection::<CreditGrant>(GRANTS);
    let after = grants.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(after.service_limits[0].consumed, cap);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 2_565_000);
    let rows = f.db.collection::<UsageMeterRow>(USAGE);
    let cpu = rows
        .find_one(doc! {"quantity":1000})
        .await
        .unwrap()
        .unwrap();
    let funding = cpu.funding.as_ref().unwrap();
    assert_eq!(funding.grant_funded, Some(cap));
    assert_eq!(funding.wallet_funded.unwrap().pico(), 5000);
    assert_eq!(
        LagoEvent::from_usage_row(&cpu, None)
            .unwrap()
            .properties
            .quantity,
        json!("0.500000")
    );
    let saved = SettlementState::capture(&f).await;
    assert!(
        !sandbox_usage::custody::accept(&f.db, &producer, &bytes)
            .await
            .unwrap()
            .0
    );
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    saved.assert_unchanged(&f).await;
    revise_event(&mut event, &bytes, 2, 800, 256);
    let correction = serde_json::to_vec(&event).unwrap();
    accept_event(&f, &producer, &correction).await;
    let corrected = accept_statement(
        &f,
        &producer,
        &corrected_statement(&event, &correction, &statement, 2),
    )
    .await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let after = grants.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(after.service_limits[0].consumed.pico(), 8_000_000);
    assert_eq!(
        after.amount.checked_sub(after.remaining).unwrap().pico(),
        8_000_000
    );
    let refund = rows
        .find_one(doc! {"quantity":-200})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        LagoEvent::from_usage_row(&refund, None)
            .unwrap()
            .properties
            .quantity,
        json!("-0.500000")
    );
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 2_560_000);
    assert_eq!(
        f.db.collection::<Document>("billing_ledger")
            .count_documents(doc! {"movement":"grant_consumed"})
            .await
            .unwrap(),
        2
    );
    // A further reduction after expiry clears usage without recreating credit.
    grants
        .update_one(doc! {}, doc! {"$set":{"expires_at":bson::DateTime::now()}})
        .await
        .unwrap();
    revise_event(&mut event, &correction, 3, 600, 256);
    let last = serde_json::to_vec(&event).unwrap();
    accept_event(&f, &producer, &last).await;
    accept_statement(
        &f,
        &producer,
        &corrected_statement(&event, &last, &corrected, 3),
    )
    .await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let expired = grants.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(expired.remaining, after.remaining);
    assert_eq!(expired.net_consumption().unwrap().pico(), 6_000_000);
    assert_eq!(expired.service_limits[0].consumed.pico(), 6_000_000);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 2_560_000);
    assert_eq!(
        f.db.collection::<Document>("billing_ledger")
            .count_documents(doc! {"movement":"grant_expired"})
            .await
            .unwrap(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn gift_expiring_between_plan_and_booking_retries_the_whole_fact() {
    use crate::models::credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant};
    let f = fixture("sandbox_gift_deadline").await;
    let (_, billing, event, _, _) = ready_fact(&f).await;
    let id = event["event_id"].as_str().unwrap();
    let grants = f.db.collection::<Document>(GRANTS);
    let now = crate::services::billing::database_now(&f.db).await.unwrap();
    let cap = Credits::from_pico(10_000_000).unwrap();
    let mut first = gift(&f, cap);
    first.insert("_id", "first");
    first.insert("batch_id", "first-batch");
    first.insert(
        "expires_at",
        bson::DateTime::from_chrono(now + Duration::minutes(5)),
    );
    let mut second = gift(&f, Credits::from_whole(1));
    second.insert(
        "expires_at",
        bson::DateTime::from_chrono(now + Duration::minutes(10)),
    );
    grants
        .insert_many([first.clone(), second.clone()])
        .await
        .unwrap();
    let before = SettlementState::capture(&f).await;
    let start = bson::DateTime::now().timestamp_millis();
    // CPU has used the first gift when the memory share loses the second.
    assert!(
        sandbox_usage::application::EXPIRE_BEFORE_BOOKING
            .scope("gift", billing.apply_sandbox_usage())
            .await
            .unwrap()
    );
    let held = raw_event_status(&f.db.collection(EVENTS), id).await;
    assert_eq!(held.financial_status, FinancialStatus::Held);
    assert_eq!(held.hold_reason.as_deref(), Some("internal_retry"));
    assert!(held.next_attempt_at.timestamp_millis() >= start + 5_000);
    before.assert_unchanged(&f).await;
    assert_eq!(
        grants
            .find_one(doc! {"_id":"first"})
            .await
            .unwrap()
            .unwrap(),
        first
    );
    assert_eq!(
        grants.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap(),
        second
    );

    // The simulated deadline rolled back too. Make it permanent for retry.
    grants
        .update_one(
            doc! {"_id":"gift"},
            doc! {"$set":{"expires_at":bson::DateTime::from_chrono(now)}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(raw_status(&f, id).await, FinancialStatus::Applied);
    let grants = f.db.collection::<CreditGrant>(GRANTS);
    let first = grants
        .find_one(doc! {"_id":"first"})
        .await
        .unwrap()
        .unwrap();
    let second = grants.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap();
    assert_eq!(first.service_limits[0].consumed, cap);
    assert_eq!(second.remaining, second.amount);
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 2_560_000);
    assert!(!billing.apply_sandbox_usage().await.unwrap());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn full_price_guard_precedes_gifts_and_grant_holds_are_quiet() {
    use super::raw_finance::hold_trace::HoldTrace;
    use tracing::instrument::WithSubscriber;
    let f = fixture("sandbox_gift_cap").await;
    let (_, billing, event, _, _) = ready_fact(&f).await;
    let id = event["event_id"].as_str().unwrap();
    let grants = f.db.collection::<Document>("credit_grants");
    // The gift covers the charge even with unrelated wallet debt below −B.
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {},
            doc! {"$set":{"balance_credits":Credits::from_micros(-500_000)}},
        )
        .await
        .unwrap();
    let original = gift(&f, Credits::from_whole(1));
    grants.insert_one(original.clone()).await.unwrap();
    let policies = f.db.collection::<Document>(PREPAID_POLICIES);
    policies
        .update_one(
            doc! {},
            doc! {"$set":{"buffer_credits":Credits::from_pico(12_559_999).unwrap()}},
        )
        .await
        .unwrap();
    let before = SettlementState::capture(&f).await;
    assert!(billing.apply_sandbox_usage().await.is_err());
    before.assert_unchanged(&f).await;
    assert_eq!(
        raw_event_status(&f.db.collection(EVENTS), id)
            .await
            .hold_reason
            .as_deref(),
        Some("fact_over_buffer")
    );
    assert_eq!(grants.find_one(doc! {}).await.unwrap().unwrap(), original);
    policies
        .update_one(
            doc! {},
            doc! {"$set":{"buffer_credits":Credits::from_pico(12_560_000).unwrap()}},
        )
        .await
        .unwrap();
    grants
        .update_one(
            doc! {},
            doc! {"$set":{"service_limits.0.reserved":Credits::from_whole(1)}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, id).await;
    let trace = HoldTrace::default();
    let at = bson::DateTime::now().timestamp_millis();
    assert!(
        sandbox_usage::hold::with_test_warnings(billing.apply_sandbox_usage())
            .with_subscriber(trace.subscriber())
            .await
            .unwrap()
    );
    trace.assert_attempts(&[]);
    let held = raw_event_status(&f.db.collection(EVENTS), id).await;
    assert_eq!(held.hold_reason.as_deref(), Some("internal_retry"));
    assert!(held.next_attempt_at.timestamp_millis() >= at + 5000);
    before.assert_unchanged(&f).await;
    grants
        .update_one(
            doc! {},
            doc! {"$set":{"service_limits.0.reserved":Credits::ZERO}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    assert_eq!(
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {"lago_acked":true})
            .await
            .unwrap(),
        2
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stale_wallet_settles_an_increase_with_an_unsent_row_but_cannot_restrict() {
    use super::{raw_custody::call_raw, standing};
    use crate::services::{billing::sandbox_standing::RestrictionHistory, identity_event_service};
    use axum::http::StatusCode;

    let f = fixture("sandbox_stale_split").await;
    standing::enable(&f).await;
    let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
    let pico = |n| Credits::from_pico(n).unwrap();
    let rows = f.db.collection::<UsageMeterRow>(USAGE);
    let wallets = f.db.collection::<Document>(WALLETS);
    // Cover CPU with a gift. Memory leaves one unacknowledged row and one
    // picocredit of settled wallet credit. No worker or read runs here.
    f.db.collection::<Document>("credit_grants")
        .insert_one(gift(&f, pico(10_000_000)))
        .await
        .unwrap();
    wallets
        .update_one(doc! {}, doc! {"$set":{"balance_credits":pico(2_560_001)}})
        .await
        .unwrap();
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":false})
            .await
            .unwrap(),
        1
    );
    assert_eq!(wallet(&f).await.pending_lago_debits, pico(2_560_000));
    let local = rows
        .find_one(doc! {"lago_acked":true})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        local.expires_at,
        Some(
            local.created_at
                + Duration::days(crate::services::billing::reconcile::ACKED_RETENTION_DAYS,)
        )
    );
    let pending = rows
        .find_one(doc! {"lago_acked":false})
        .await
        .unwrap()
        .unwrap();
    assert!(pending.expires_at.is_none());

    let old = bson::DateTime::from_chrono(Utc::now() - Duration::minutes(6));
    wallets
        .update_one(doc! {}, doc! {"$set":{"balance_synced_at":old}})
        .await
        .unwrap();
    // The CPU decrease restores half the memory increase to the gift.
    // Admit only when the full revised price fits, even with a stale wallet.
    revise_event(&mut event, &bytes, 2, 900, 456);
    let correction = serde_json::to_vec(&event).unwrap();
    accept_event(&f, &producer, &correction).await;
    accept_statement(
        &f,
        &producer,
        &corrected_statement(&event, &correction, &statement, 2),
    )
    .await;
    let id = event["event_id"].as_str().unwrap();
    let policies = f.db.collection::<Document>(PREPAID_POLICIES);
    policies
        .update_one(doc! {}, doc! {"$set":{"buffer_credits":pico(13_559_999)}})
        .await
        .unwrap();
    assert!(billing.apply_sandbox_usage().await.is_err());
    assert_eq!(
        raw_event_status(&f.db.collection(EVENTS), id)
            .await
            .hold_reason
            .as_deref(),
        Some("fact_over_buffer")
    );
    policies
        .update_one(doc! {}, doc! {"$set":{"buffer_credits":pico(13_560_000)}})
        .await
        .unwrap();
    retry_raw_event(&f, id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(raw_status(&f, id).await, FinancialStatus::Applied);
    let memory = rows.find_one(doc! {"quantity":200}).await.unwrap().unwrap();
    let split = memory.funding.unwrap();
    assert_eq!(split.grant_funded, Some(pico(1_000_000)));
    assert_eq!(split.wallet_funded, Some(pico(1_000_000)));
    let after = wallet(&f).await;
    assert_eq!(after.pending_lago_debits, pico(3_560_000));
    assert_eq!(after.balance_synced_at, old.to_chrono());
    assert!(
        RestrictionHistory::read(&f.db, None, &f.owner)
            .await
            .unwrap()
            .periods
            .is_empty()
    );

    assert!(
        RestrictionHistory::read(&f.db, None, &f.owner)
            .await
            .unwrap()
            .crossing
            .is_some()
    );
    // The provider responds, but delivery still prevents a verified read.
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    let (f, router, token) = standing::configure(Fixture { billing, ..f }).await;
    let path = format!("/standing/{}", f.owner);
    let (status, _) = call_raw(&router, Some(&token), "GET", &path, vec![]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(wallet(&f).await.balance_synced_at, old.to_chrono());
    assert!(
        f.db.collection::<Document>("billing_wallet_refresh_requests")
            .find_one(doc! {"_id":&after.id})
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        f.db.collection::<Document>(identity_event_service::COLLECTION_NAME)
            .count_documents(doc! {"standing_service_id":&f.service.id})
            .await
            .unwrap(),
        0
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn parallel_zero_remembers_only_the_winning_crossing() {
    use crate::services::billing::sandbox_standing::RestrictionHistory;
    let f = fixture("sandbox_crossing").await;
    super::standing::enable(&f).await;
    let (_, billing, event, _, _) = ready_fact(&f).await;
    let grants = f.db.collection::<Document>("credit_grants");
    grants
        .insert_one(gift(&f, Credits::from_micros(1)))
        .await
        .unwrap();
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":Credits::from_pico(1).unwrap()}},
        )
        .await
        .unwrap();
    let (a, b) = tokio::join!(billing.apply_sandbox_usage(), billing.apply_sandbox_usage());
    assert!(matches!(a, Ok(true)) || matches!(b, Ok(true)));
    let row = raw_event_status(
        &f.db.collection(EVENTS),
        event["event_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(row.financial_status, FinancialStatus::Applied);
    assert!(
        row.hold_reason.is_none() && row.hold_delay_ms.is_none() && row.untried_siblings.is_none()
    );
    // No standing worker or GET ran. A rapid top-up cannot erase the start.
    let booked = grants.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap();
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 11_560_000);
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":Credits::from_whole(1)}},
        )
        .await
        .unwrap();
    let history = RestrictionHistory::read(&f.db, None, &f.owner)
        .await
        .unwrap();
    assert!(history.periods.is_empty());
    let crossing = history.crossing.unwrap();
    assert_eq!(
        crossing.at_ms,
        booked
            .get_datetime("updated_at")
            .unwrap()
            .timestamp_millis()
    );
    assert!(Uuid::parse_str(&crossing.token).is_ok());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn late_disk_waived_correction_and_running_replacement() {
    pending_disk(true, 1999).await;
}

#[tokio::test]
async fn paused_disk_charged_after_crossing_lifts() {
    pending_disk(false, 1999).await;
}

#[tokio::test]
async fn paused_disk_ending_at_the_crossing_never_waits() {
    pending_disk(false, 2000).await;
}

async fn pending_disk(confirm: bool, crossing_ms: i64) {
    use super::raw_finance::hold_trace::HoldTrace;
    use crate::models::sandbox_usage::Application;
    use tracing::instrument::WithSubscriber;
    let f = fixture(if crossing_ms == 2000 {
        "sandbox_boundary_disk"
    } else if confirm {
        "sandbox_late_disk"
    } else {
        "sandbox_lifted_disk"
    })
    .await;
    let (producer, billing) = setup_authority(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    setup_epoch(&f, &stream, &digest(&opening)).await;
    accept_event(&f, &producer, &opening).await;
    let wallets = f.db.collection::<Document>(WALLETS);
    wallets
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"cma_crossing":{"at_ms":crossing_ms,"token":Uuid::new_v4().to_string()}}},
        )
        .await
        .unwrap();
    let mut event = allocated_v2(&f.owner, &stream, digest(&opening));
    let home = json!({"id":"home-fixture","generation":"1"});
    let mut previous = Vec::new();
    let mut proof = Vec::new();
    for (revision, disk, running) in [
        (1_u64, 8_i64, false),
        (2, 4, false),
        (3, 4, true),
        (4, 4, false),
    ] {
        if revision > 1 {
            revise_event(&mut event, &previous, revision, u64::from(running), 0);
        }
        let fact = &mut event["facts"][0];
        fact["resource"]["home_id"] = home["id"].clone();
        fact["resource"]["home_generation"] = home["generation"].clone();
        let uptime = if running { "2000" } else { "0" };
        fact["lifecycle_state"] = json!(if running { "active" } else { "paused" });
        fact["allocation"] = json!({"cpu_millis":u64::from(running).to_string(),"memory_mib":"0","disk_gib":disk.to_string()});
        fact["quantities"] = json!({"sandbox_cpu_millis_seconds":(u64::from(running)*2).to_string(),"sandbox_memory_mib_seconds":"0","sandbox_disk_gib_seconds":(disk*2).to_string()});
        fact["audit_time"] = json!({"compute_uptime_ms":uptime,"paused_ms":if running {"0"} else {"2000"},"retained_home_ms":"2000"});
        for (key, time) in [("cpu", uptime), ("memory", uptime), ("disk", "2000")] {
            fact["coverage"][key]["covered_binding_ms"] = json!(time);
            fact["coverage"][key]["expected_binding_ms"] = json!(time);
        }
        previous = serde_json::to_vec(&event).unwrap();
        accept_event(&f, &producer, &previous).await;
        let mut statement = if revision == 1 {
            completeness_statement(&event, &previous)
        } else {
            corrected_statement(&event, &previous, &proof, revision)
        };
        let mut contribution = statement["contributions"][0].clone();
        contribution["dimension"] = json!("disk");
        contribution["resource"] = home.clone();
        statement["timeline"][0]["home"] = home.clone();
        if !running {
            statement["timeline"][0]["compute"] = Value::Null;
            statement["contributions"] = json!([]);
        }
        statement["contributions"]
            .as_array_mut()
            .unwrap()
            .push(contribution);
        proof = accept_statement(&f, &producer, &statement).await;
        if revision == 1 && crossing_ms < 2000 {
            let id = event["event_id"].as_str().unwrap();
            let trace = HoldTrace::default();
            let at = bson::DateTime::now().timestamp_millis();
            assert!(
                sandbox_usage::hold::with_test_warnings(billing.apply_sandbox_usage())
                    .with_subscriber(trace.subscriber())
                    .await
                    .unwrap()
            );
            trace.assert_attempts(&[]);
            let held = raw_event_status(&f.db.collection(EVENTS), id).await;
            assert_eq!(held.hold_reason.as_deref(), Some("internal_retry"));
            assert!(held.next_attempt_at.timestamp_millis() >= at + 5000);
            assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
            let mut update = doc! {"$unset":{"cma_crossing":""}};
            if confirm {
                update.insert("$set",doc!{"cma_restrictions":[
                    {"start_ms":1999_i64,"end_ms":3000_i64},{"start_ms":5000_i64,"end_ms":6000_i64}
                ]});
            }
            wallets.update_one(doc! {}, update).await.unwrap();
            retry_raw_event(&f, id).await;
        }
        assert!(billing.apply_sandbox_usage().await.unwrap());
        let saved =
            f.db.collection::<Application>(APPLICATIONS)
                .find_one(
                    doc! {"metric":"sandbox_disk_gib_seconds","evidence_revision":revision as i64},
                )
                .await
                .unwrap()
                .unwrap();
        let charge = &saved.cumulative[0];
        assert_eq!(charge.quantity, disk);
        if !confirm {
            assert!(charge.waived_reason.is_none());
            assert_eq!(charge.base.pico(), 80_000);
            break;
        }
        if !running {
            assert_eq!(
                charge.waived_reason.as_deref(),
                Some("paused_disk_while_restricted")
            );
            assert_eq!(
                charge.gross_waived_base.unwrap().pico(),
                i128::from(disk) * 10_000
            );
            assert_eq!((charge.base, charge.tax), (Credits::ZERO, Credits::ZERO));
            if revision == 4 {
                assert_eq!(saved.deliveries.len(), 1);
                assert_eq!(saved.deliveries[0].quantity, -4);
                assert_eq!(saved.deliveries[0].base.pico(), -40_000);
                assert_eq!(
                    f.db.collection::<Document>(USAGE)
                        .count_documents(doc! {"quantity":{"$lt":0}})
                        .await
                        .unwrap(),
                    2
                );
            } else {
                assert!(saved.deliveries.is_empty());
                for name in [USAGE, "billing_ledger"] {
                    assert_eq!(
                        f.db.collection::<Document>(name)
                            .count_documents(doc! {})
                            .await
                            .unwrap(),
                        0
                    );
                }
            }
            assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
            // Even without the original window the paused correction is sticky.
            wallets
                .update_one(
                    doc! {},
                    doc! {"$unset":{"cma_restrictions":""},
                    "$set":{"cma_crossing":{"at_ms":1999_i64,"token":Uuid::new_v4().to_string()}}},
                )
                .await
                .unwrap();
        } else {
            assert!(charge.waived_reason.is_none());
            assert_eq!(saved.deliveries[0].quantity, 4);
            assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 50_000);
            wallets
                .update_one(
                    doc! {},
                    doc! {"$unset":{"cma_crossing":""},
                    "$set":{"cma_restrictions":[{"start_ms":1999_i64,"end_ms":3000_i64}]}},
                )
                .await
                .unwrap();
            f.db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME)
                .update_one(doc! {}, doc! {"$unset":{"fixture_payer":""}})
                .await
                .unwrap();
        }
        let saved = SettlementState::capture(&f).await;
        assert!(
            !sandbox_usage::custody::accept(&f.db, &producer, &previous)
                .await
                .unwrap()
                .0
        );
        assert!(!billing.apply_sandbox_usage().await.unwrap());
        saved.assert_unchanged(&f).await;
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn debit_holds_an_unselected_payer_a_low_limit_below_buffer_and_sandbox_allowances() {
    let f = fixture("sandbox_selected").await;
    let (_, billing, event, _, _) = ready_fact(&f).await;
    let id = event["event_id"].as_str().unwrap();
    let before = SettlementState::capture(&f).await;
    let settings =
        f.db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME);
    let allowances = f.db.collection::<Document>("usage_allowances");
    for fields in [
        doc! {"fixture_payer":Uuid::new_v4().to_string()},
        doc! {"fixture_payer":&f.owner,"standing_low_limit_credits":Credits::from_whole(4)},
        doc! {"standing_low_limit_credits":Credits::from_whole(5)},
    ] {
        if !fields.contains_key("fixture_payer") {
            allowances.insert_one(doc! {"is_active":true,"metric":METRICS[0].as_str(),
                "service_id":&f.service.id,"target_kind":"selected_users","target_user_ids":[&f.owner]}).await.unwrap();
        }
        settings
            .update_one(doc! {}, doc! {"$set":fields})
            .await
            .unwrap();
        retry_raw_event(&f, id).await;
        assert!(billing.apply_sandbox_usage().await.is_err());
        assert_eq!(
            raw_event_status(&f.db.collection(EVENTS), id)
                .await
                .hold_reason
                .as_deref(),
            Some("policy_unproven")
        );
        before.assert_unchanged(&f).await;
    }
    allowances
        .update_one(doc! {}, doc! {"$set":{"metric":"input_tokens"}})
        .await
        .unwrap();
    retry_raw_event(&f, id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 12_560_000);
    f.db.drop().await.unwrap();
}

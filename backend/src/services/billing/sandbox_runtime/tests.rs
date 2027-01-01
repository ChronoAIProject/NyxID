//! Real replica-set transactions; only the external provider is replaced.
use super::super::lago_client::*;
use super::*;
use crate::{
    config::AppConfig,
    models::{downstream_service::DownstreamService, user::UserType},
};
use async_trait::async_trait;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct Acceptance {
    observed: tokio::sync::oneshot::Sender<()>,
    resume: tokio::sync::oneshot::Receiver<()>,
}

struct Provider {
    responses: Mutex<std::collections::VecDeque<LagoError>>,
    sent: Mutex<Vec<LagoEvent>>,
    pause: Mutex<Option<Acceptance>>,
    tax_pause: Mutex<Option<Acceptance>>,
    owner: String,
    plan: String,
    rates: Mutex<Vec<PlanRate>>,
    available: AtomicBool,
    tax_available: AtomicBool,
    tax_percent: Mutex<Credits>,
    lost_ack: AtomicBool,
    balance_readback: AtomicBool,
    pair: Mutex<Option<WalletPair>>,
    reads: AtomicUsize,
    accrued: Mutex<Option<Credits>>,
    usage_reads: AtomicUsize,
    attempts: AtomicUsize,
    wallet_checks: AtomicUsize,
    events: Mutex<std::collections::BTreeMap<String, LagoEvent>>,
    reversals: Mutex<Vec<(String, String, i64)>>,
}
#[async_trait]
impl LagoApi for Provider {
    async fn record_external_credit_refund(
        &self,
        _: &BillingWallet,
        purchase: &str,
        refund: &external_purchases::ExternalReversal<'_>,
        _: &str,
    ) -> AppResult<String> {
        assert!(!refund.cancel_only);
        assert_eq!(refund.provider_id, "re_fixture");
        self.reversals.lock().unwrap().push((
            purchase.to_owned(),
            refund.decision_id.to_owned(),
            refund.protected_minor,
        ));
        let mut pair = self.pair.lock().unwrap();
        let wallet = pair.as_mut().unwrap();
        wallet.settled = wallet
            .settled
            .checked_sub(Credits::from_whole(refund.credits))?;
        Ok(refund.decision_id.to_owned())
    }

    async fn ensure_customer(&self, _: &OwnerProvisionInput) -> AppResult<String> {
        panic!("must not provision")
    }
    async fn ensure_subscription(&self, _: &str, _: &str) -> AppResult<String> {
        panic!("must not provision")
    }
    async fn sync_standard_charge(&self, _: &str, input: &ServicePriceSync) -> AppResult<()> {
        if !self.available.load(Ordering::SeqCst) {
            return Err(unavailable("Test provider unavailable"));
        }
        let pico =
            i64::try_from(input.credits_per_unit.parse::<Credits>().unwrap().pico()).unwrap();
        let mut rates = self.rates.lock().unwrap();
        rates.retain(|r| r.lago_metric_code != input.metric_code);
        rates.push(PlanRate {
            lago_metric_code: input.metric_code.clone(),
            credits_per_unit_pico: Some(pico),
            credits_per_unit_micros: pico / 1_000_000,
        });
        Ok(())
    }
    async fn plan_charges(&self, _: &str) -> AppResult<Vec<serde_json::Value>> {
        Ok(self.rates.lock().unwrap().iter().map(|rate| serde_json::json!({
            "billable_metric_code": rate.lago_metric_code,
            "charge_model": "standard",
            "properties": {"amount": Credits::from_pico(i128::from(rate.credits_per_unit_pico.unwrap())).unwrap().to_string()}
        })).collect())
    }
    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.sent.lock().unwrap().push(event.clone());
        if let Some(error) = self.responses.lock().unwrap().pop_front() {
            return Err(error);
        }
        {
            let mut events = self.events.lock().unwrap();
            if events.contains_key(&event.transaction_id) {
                return Err(LagoError::duplicate(
                    "Retained transaction already accepted",
                ));
            }
            events.insert(event.transaction_id.clone(), event.clone());
        }
        let pause = self.pause.lock().unwrap().take();
        if let Some(pause) = pause {
            pause.observed.send(()).unwrap();
            pause.resume.await.unwrap();
        }
        if self.lost_ack.swap(false, Ordering::SeqCst) {
            return Err(LagoError::retry("Accepted event response was lost"));
        }
        Ok(LagoAck {
            transaction_id: event.transaction_id.clone(),
        })
    }
    async fn record_events_batch(&self, _: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        panic!("unused")
    }
    async fn current_usage(&self, customer: &str, subscription: &str) -> AppResult<LagoUsage> {
        self.usage_reads.fetch_add(1, Ordering::SeqCst);
        crate::services::billing::lago_client::require_subscription_id(subscription)?;
        if !self.balance_readback.load(Ordering::SeqCst) {
            return Err(unavailable("Usage read unavailable in this fixture"));
        }
        let events = self.events.lock().unwrap();
        let rates = self.rates.lock().unwrap();
        let mut accrued = Credits::ZERO;
        let mut charges = std::collections::BTreeMap::<String, Credits>::new();
        for event in events.values() {
            let quantity = &event.properties.quantity;
            let units = match quantity.as_str() {
                Some(decimal) => decimal.parse::<Credits>().unwrap(),
                None => Credits::from_whole(quantity.as_i64().unwrap()),
            };
            let total = charges.entry(event.code.clone()).or_default();
            *total = total.checked_add(units)?;
        }
        let percent = *self.tax_percent.lock().unwrap();
        for (code, units) in &charges {
            let rate = rates
                .iter()
                .find(|rate| &rate.lago_metric_code == code)
                .unwrap();
            let product = units
                .pico()
                .checked_mul(i128::from(rate.credits_per_unit_pico.unwrap()))
                .unwrap();
            let scale = crate::models::credits::SCALE;
            assert_eq!(product % scale, 0);
            let base = Credits::from_pico(product / scale)?;
            accrued = accrued.checked_add(base)?;
            if percent != Credits::ZERO {
                accrued = accrued.checked_add(super::super::taxes::tax_half_up(base, percent)?)?;
            }
        }
        if let Some(amount) = *self.accrued.lock().unwrap() {
            accrued = amount;
        }
        Ok(LagoUsage {
            customer_id: customer.into(),
            subscription_id: subscription.into(),
            raw: serde_json::json!({
                "amount_cents": accrued.checked_mul(100).unwrap().to_string(),
                "charges": charges.into_iter().map(|(code, units)| {
                    let units = if units.pico() % crate::models::credits::SCALE == 0 {
                        serde_json::json!(units.legacy_whole().unwrap())
                    } else {
                        serde_json::json!(units.to_string())
                    };
                    serde_json::json!({"code": code, "units": units})
                }).collect::<Vec<_>>()
            }),
        })
    }
    async fn wallet_reading(
        &self,
        customer: &str,
        wallet_id: Option<&str>,
    ) -> AppResult<WalletReading> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let balance = self.wallet_balance_exact(customer).await?;
        let pair = self.pair.lock().unwrap().clone();
        if let (Some(expected), Some(pair)) = (wallet_id, &pair)
            && expected != pair.wallet_id.as_str()
        {
            return Err(unavailable("Wallet binding changed"));
        }
        Ok(WalletReading {
            balance: pair.as_ref().map_or(balance, |p| p.settled),
            binding_mismatch: false,
            pair,
        })
    }
    async fn wallet_balance(&self, _: &str) -> AppResult<i64> {
        if self.balance_readback.load(Ordering::SeqCst) {
            Ok(10)
        } else {
            Err(unavailable("Balance refresh unavailable in this fixture"))
        }
    }
    async fn entitlements(&self, _: &str) -> AppResult<Vec<Entitlement>> {
        Ok(vec![Entitlement {
            code: "all_services".into(),
            raw: serde_json::json!({}),
        }])
    }
    async fn tax_config(&self, _: &str, _: &str) -> AppResult<LagoTaxConfig> {
        let pause = self.tax_pause.lock().unwrap().take();
        if let Some(pause) = pause {
            pause.observed.send(()).unwrap();
            pause.resume.await.unwrap();
        }
        if !self.tax_available.load(Ordering::SeqCst) {
            return Err(unavailable("Tax read unavailable in this fixture"));
        }
        let mut config = super::super::taxes::zero_config();
        let percent = *self.tax_percent.lock().unwrap();
        if percent != Credits::ZERO {
            config.plan["taxes"] =
                serde_json::json!([{"code":"sales","name":"Sales tax","rate":percent.to_string()}]);
        }
        Ok(config)
    }
    async fn verify_sandbox_wallet(&self, customer_id: &str, wallet_id: &str) -> AppResult<()> {
        self.wallet_checks.fetch_add(1, Ordering::SeqCst);
        if self.available.load(Ordering::SeqCst)
            && customer_id == self.owner
            && wallet_id == "test-wallet"
        {
            Ok(())
        } else {
            Err(unavailable("Sandbox wallet proof rejected by fixture"))
        }
    }
    async fn sandbox_subscription(
        &self,
        subscription: &str,
        _: &[String],
    ) -> AppResult<SandboxProviderSnapshot> {
        if !self.available.load(Ordering::SeqCst) {
            return Err(unavailable("Test provider unavailable"));
        }
        Ok(SandboxProviderSnapshot {
            subscription: RuntimeSubscription {
                external_id: subscription.into(),
                external_customer_id: self.owner.clone(),
                plan_code: self.plan.clone(),
                status: "active".into(),
            },
            rates: self.rates.lock().unwrap().clone(),
        })
    }
}

struct Fixture {
    db: Database,
    billing: BillingService,
    producer: ProducerAuthority,
    provider: Arc<Provider>,
    owner: String,
    service: DownstreamService,
}

fn allocation() -> SandboxAllocation {
    SandboxAllocation {
        cpu_millis: 1000,
        memory_mib: 1024,
        disk_gib: 10,
    }
}

async fn fixture(name: &str) -> Fixture {
    let db = crate::test_utils::connect_transaction_test_database(name).await;
    fixture_with_database(db).await
}

async fn fixture_with_database(db: Database) -> Fixture {
    fixture_with_rates(db, |_| "0.00000001".parse().unwrap()).await
}

async fn fixture_with_rates(db: Database, rate: impl Fn(BillingMetric) -> Credits) -> Fixture {
    super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
        super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
    ));
    crate::db::ensure_indexes(&db).await.unwrap();
    crate::services::billing::sandbox_usage::schema::migrate(&db)
        .await
        .unwrap();
    let owner = Uuid::new_v4().to_string();
    db.collection::<crate::models::user::User>("users")
        .insert_one(crate::test_utils::test_user(&owner, UserType::Person))
        .await
        .unwrap();
    crate::services::feature_flag_service::set_platform_override(
        &db,
        "experimental:billing",
        &crate::services::feature_flag_service::FlagTarget::Global,
        true,
        &owner,
    )
    .await
    .unwrap();
    crate::services::feature_flag_service::set_platform_override(
        &db,
        crate::services::feature_flag_service::CMA_SANDBOX_BILLING_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::User(owner.clone()),
        true,
        &owner,
    )
    .await
    .unwrap();
    let now = bson::DateTime::now();
    db.collection::<Document>(WALLETS).insert_one(doc! {
        "_id":Uuid::new_v4().to_string(),"owner_id":&owner,"lago_customer_id":&owner,
        "lago_wallet_id":"test-wallet","lago_subscription_id":"test-subscription","plan_kind":"prepaid",
        "balance_credits":Credits::from_whole(10),"reserved_credits":Credits::ZERO,"pending_lago_debits":Credits::ZERO,
        "pending_topup_expiry_credits":Credits::ZERO,"overdraft_cap_credits":Credits::ZERO,"has_payment_instrument":false,
        "suspended":false,"collection_state":"good","created_at":now,"updated_at":now,"balance_synced_at":now,
    }).await.unwrap();
    super::super::taxes::seed_test_profiles(&db).await;
    let producer_id = Uuid::new_v4().to_string();
    let jti = Uuid::new_v4().to_string();
    db.collection::<Document>("service_accounts").insert_one(doc! {
        "_id":&producer_id,"name":"CMA test","client_id":format!("sa_{}",Uuid::new_v4().simple()),
        "client_secret_hash":"test-only","secret_prefix":"test","allowed_scopes":WRITE_SCOPE,
        "is_active":true,"credential_generation":0_i64,"purpose":"general","created_by":&owner,"created_at":now,"updated_at":now,
    }).await.unwrap();
    db.collection::<Document>("service_account_tokens").insert_one(doc! {
        "_id":Uuid::new_v4().to_string(),"jti":&jti,"service_account_id":&producer_id,"scope":WRITE_SCOPE,
        "revoked":false,"credential_generation":0_i64,"expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::hours(1)),"created_at":now,
    }).await.unwrap();
    let mut service = crate::test_utils::test_auto_connected_catalog_service();
    service.slug = "cma".into();
    let prices = METRICS
        .into_iter()
        .map(|metric| SandboxPriceSnapshot {
            metric,
            lago_metric_code: format!("cma_{}_v1", metric.as_str()),
            credits_per_unit: rate(metric),
        })
        .collect::<Vec<_>>();
    let mut rates = vec![];
    for price in &prices {
        let pico = i64::try_from(price.credits_per_unit.pico()).unwrap();
        db.collection::<Document>("billing_rate_cache").insert_one(doc! {
            "_id":format!("{}:*",price.lago_metric_code),"lago_metric_code":&price.lago_metric_code,
            "credits_per_unit_pico":pico,"credits_per_unit_micros":pico/1_000_000,"synced_at":now,
        }).await.unwrap();
        rates.push(PlanRate {
            lago_metric_code: price.lago_metric_code.clone(),
            credits_per_unit_pico: Some(pico),
            credits_per_unit_micros: pico / 1_000_000,
        });
    }
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(&service)
        .await
        .unwrap();
    db.collection::<crate::models::sandbox_billing_settings::SandboxBillingSettings>(
        crate::models::sandbox_billing_settings::COLLECTION_NAME,
    )
    .insert_one(
        crate::models::sandbox_billing_settings::SandboxBillingSettings {
            standing_receiver_client_id: None,
            standing_low_limit_credits: None,
            selected_policy_id: None,
            service_id: service.id.clone(),
            authorized_producer_service_account_id: Some(producer_id.clone()),
            revision: 1,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    let config = Arc::new(AppConfig {
        billing_enabled: true,
        ..crate::test_utils::test_app_config()
    });
    let provider = Arc::new(Provider {
        responses: Mutex::default(),
        sent: Mutex::default(),
        pause: Mutex::default(),
        tax_pause: Mutex::default(),
        owner: owner.clone(),
        plan: config.lago_plan_code.clone(),
        rates: Mutex::new(rates),
        available: AtomicBool::new(true),
        tax_available: AtomicBool::new(true),
        tax_percent: Mutex::new(Credits::ZERO),
        lost_ack: AtomicBool::new(false),
        balance_readback: AtomicBool::new(false),
        pair: Mutex::new(None),
        reads: AtomicUsize::new(0),
        accrued: Mutex::new(None),
        usage_reads: AtomicUsize::new(0),
        attempts: AtomicUsize::new(0),
        wallet_checks: AtomicUsize::new(0),
        events: Mutex::new(Default::default()),
        reversals: Mutex::default(),
    });
    super::super::sandbox_rates::ensure_indexes(&db)
        .await
        .unwrap();
    db.collection::<crate::models::sandbox_rate_card::SandboxRateCard>(
        crate::models::sandbox_rate_card::COLLECTION_NAME,
    )
    .insert_one(crate::models::sandbox_rate_card::SandboxRateCard {
        id: Uuid::new_v4().to_string(),
        version: 1,
        effective_from: Utc::now() - Duration::days(1),
        plan_code: config.lago_plan_code.clone(),
        prices,
        sync_status: PricingSyncStatus::Synced,
        created_by: None,
        created_at: Utc::now(),
    })
    .await
    .unwrap();
    let billing = BillingService::new_with_lago(db.clone(), config, provider.clone());
    let producer = authorize_producer(&db, &producer_id, WRITE_SCOPE, &jti)
        .await
        .unwrap();
    Fixture {
        db,
        billing,
        producer,
        provider,
        owner,
        service,
    }
}

async fn request(f: &Fixture, seconds: i64) -> ReserveSandboxWindow {
    let sandbox = format!("sbx_{}", Uuid::new_v4().simple());
    let quote = f
        .billing
        .quote_sandbox(&f.producer, &f.owner, &sandbox, allocation())
        .await
        .unwrap();
    ReserveSandboxWindow {
        request_id: Uuid::new_v4().to_string(),
        quote_id: quote.id,
        owner_id: f.owner.clone(),
        sandbox_id: sandbox,
        runtime_generation: 1,
        operation_id: Uuid::new_v4().to_string(),
        previous_window_id: None,
        seconds,
        allocation: allocation(),
    }
}

async fn wallet(f: &Fixture) -> BillingWallet {
    f.db.collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":&f.owner})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn committed_receipt_replays_during_provider_outage_and_disabled_admission() {
    let f = fixture("sandbox_receipt").await;
    let input = request(&f, 60).await;
    let first = f
        .billing
        .reserve_sandbox_window(&f.producer, input.clone())
        .await
        .unwrap();
    let held = wallet(&f).await.reserved_credits;
    assert!(held > Credits::ZERO);
    assert_eq!(first.components.len(), 3);
    f.provider.available.store(false, Ordering::SeqCst);
    crate::services::feature_flag_service::set_platform_override(
        &f.db,
        crate::services::feature_flag_service::CMA_SANDBOX_BILLING_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::User(f.owner.clone()),
        false,
        &f.owner,
    )
    .await
    .unwrap();
    let replay = f
        .billing
        .reserve_sandbox_window(&f.producer, input.clone())
        .await
        .unwrap();
    assert_eq!(replay.id, first.id);
    assert_eq!(wallet(&f).await.reserved_credits, held);
    let mut changed = input;
    changed.seconds += 1;
    assert!(matches!(
        f.billing.reserve_sandbox_window(&f.producer, changed).await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {})
            .await
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn three_component_insufficient_funds_rolls_back_every_hold_and_acceptance() {
    let f = fixture("sandbox_atomic").await;
    let input = request(&f, 60).await;
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":"0.001218".parse::<Credits>().unwrap()}},
        )
        .await
        .unwrap();
    assert!(
        f.billing
            .reserve_sandbox_window(&f.producer, input.clone())
            .await
            .is_err()
    );
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    for collection in [WINDOW_COLLECTION, CURSOR_COLLECTION, USAGE] {
        assert_eq!(
            f.db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    let quote =
        f.db.collection::<SandboxBillingQuote>(QUOTE_COLLECTION)
            .find_one(doc! {"_id":&input.quote_id})
            .await
            .unwrap()
            .unwrap();
    assert!(quote.accepted_at.is_none());
}

#[tokio::test]
async fn concurrent_sandboxes_share_the_same_strict_wallet_capacity() {
    let f = fixture("sandbox_competing").await;
    let one = request(&f, 60).await;
    let two = request(&f, 60).await;
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":"0.0013".parse::<Credits>().unwrap()}},
        )
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        f.billing.reserve_sandbox_window(&f.producer, one),
        f.billing.reserve_sandbox_window(&f.producer, two)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        f.db.collection::<Document>(WINDOW_COLLECTION)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    let wallet = wallet(&f).await;
    assert!(wallet.reserved_credits <= wallet.balance_credits);
}

#[tokio::test]
async fn producer_revocation_after_extraction_cannot_commit_money() {
    let f = fixture("sandbox_revoke").await;
    let input = request(&f, 60).await;
    f.db.collection::<Document>("service_account_tokens")
        .update_one(
            doc! {"jti":&f.producer.token_jti},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(matches!(
        f.billing.reserve_sandbox_window(&f.producer, input).await,
        Err(AppError::Forbidden(_))
    ));
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    assert!(
        authorize_producer(&f.db, &f.producer.id, "proxy", &f.producer.token_jti)
            .await
            .is_err()
    );
    assert!(
        authorize_producer(
            &f.db,
            &Uuid::new_v4().to_string(),
            WRITE_SCOPE,
            &f.producer.token_jti
        )
        .await
        .is_err()
    );
}

// Move a synthetic funded test window into the past without sleeping. The
// duration, funded quantities and every identity stay exactly as admitted.
async fn elapsed(f: &Fixture, mut window: SandboxBillingWindow) -> SandboxBillingWindow {
    let duration = window.covered_until - window.covered_from;
    window.covered_until = Utc::now().timestamp() - 10;
    window.covered_from = window.covered_until - duration;
    f.db.collection::<SandboxBillingWindow>(WINDOW_COLLECTION)
        .replace_one(doc! {"_id":&window.id}, &window)
        .await
        .unwrap();
    window
}
fn interval(
    revision: i64,
    start: i64,
    end: i64,
    allocation: SandboxAllocation,
) -> SandboxIntervalEvidence {
    SandboxIntervalEvidence {
        revision,
        started_at: start,
        ended_at: end,
        quantity: SandboxUsageQuantity {
            cpu_millis_seconds: allocation.cpu_millis * (end - start),
            memory_mib_seconds: allocation.memory_mib * (end - start),
            disk_gib_seconds: allocation.disk_gib * (end - start),
        },
        allocation,
    }
}
fn evidence(window: &SandboxBillingWindow) -> SandboxEvidence {
    SandboxEvidence {
        window_id: window.id.clone(),
        owner_id: window.owner_id.clone(),
        sandbox_id: window.sandbox_id.clone(),
        runtime_generation: window.runtime_generation,
        intervals: vec![
            interval(
                1,
                window.covered_from,
                window.covered_from + 1,
                allocation(),
            ),
            interval(
                2,
                window.covered_from + 1,
                window.covered_until,
                SandboxAllocation {
                    cpu_millis: 0,
                    memory_mib: 0,
                    disk_gib: 10,
                },
            ),
        ],
    }
}

#[tokio::test]
async fn paused_compute_and_retained_disk_settle_exactly_once_through_shared_ledger() {
    let f = fixture("sandbox_settle").await;
    let input = request(&f, 2).await;
    let window = elapsed(
        &f,
        f.billing
            .reserve_sandbox_window(&f.producer, input)
            .await
            .unwrap(),
    )
    .await;
    let proof = evidence(&window);
    let completed = f
        .billing
        .finalize_sandbox_window(&f.producer, proof.clone())
        .await
        .unwrap();
    assert_eq!(
        completed
            .components
            .iter()
            .map(|c| c.finalized_quantity.unwrap())
            .collect::<Vec<_>>(),
        vec![1000, 1024, 20]
    );
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    let debits = wallet(&f).await.pending_lago_debits;
    assert_eq!(debits, "0.00002044".parse().unwrap());
    let postings =
        f.db.collection::<Document>("billing_ledger")
            .count_documents(doc! {})
            .await
            .unwrap();
    f.billing
        .finalize_sandbox_window(&f.producer, proof.clone())
        .await
        .unwrap();
    assert_eq!(wallet(&f).await.pending_lago_debits, debits);
    assert_eq!(
        f.db.collection::<Document>("billing_ledger")
            .count_documents(doc! {})
            .await
            .unwrap(),
        postings
    );
    let mut changed = proof;
    changed.intervals[1] = interval(
        2,
        window.covered_from + 1,
        window.covered_until,
        allocation(),
    );
    assert!(matches!(
        f.billing
            .finalize_sandbox_window(&f.producer, changed)
            .await,
        Err(AppError::Conflict(_))
    ));
    let row =
        f.db.collection::<UsageMeterRow>(USAGE)
            .find_one(doc! {"_id":&completed.components[0].usage_row_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        verify_usage_provider_rate(&f.db, f.provider.as_ref(), &row)
            .await
            .unwrap()
            .map(|target| target.subscription_id),
        Some("test-subscription".into())
    );
    f.provider.available.store(false, Ordering::SeqCst);
    assert!(
        verify_usage_provider_rate(&f.db, f.provider.as_ref(), &row)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn incomplete_future_or_wrong_identity_evidence_cannot_release_holds() {
    let f = fixture("sandbox_bad_evidence").await;
    let input = request(&f, 2).await;
    let funded = f
        .billing
        .reserve_sandbox_window(&f.producer, input)
        .await
        .unwrap();
    let held = wallet(&f).await.reserved_credits;
    assert!(
        f.billing
            .finalize_sandbox_window(&f.producer, evidence(&funded))
            .await
            .is_err()
    );
    let window = elapsed(&f, funded).await;
    let mut incomplete = evidence(&window);
    incomplete.intervals.pop();
    assert!(
        f.billing
            .finalize_sandbox_window(&f.producer, incomplete)
            .await
            .is_err()
    );
    let mut wrong = evidence(&window);
    wrong.runtime_generation += 1;
    assert!(
        f.billing
            .finalize_sandbox_window(&f.producer, wrong)
            .await
            .is_err()
    );
    assert_eq!(wallet(&f).await.reserved_credits, held);
    assert_eq!(
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {"quantity":{"$ne":bson::Bson::Null}})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn catalog_identity_drift_and_expired_quote_do_not_admit_usage() {
    let f = fixture("sandbox_price_drift").await;
    let input = request(&f, 60).await;
    f.db.collection::<Document>(QUOTE_COLLECTION).update_one(doc! {"_id":&input.quote_id},doc! {"$set":{"accept_before":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(1))}}).await.unwrap();
    assert!(
        f.billing
            .reserve_sandbox_window(&f.producer, input)
            .await
            .is_err()
    );
    let input = request(&f, 60).await;
    f.db.collection::<Document>("downstream_services")
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{"slug":"changed-catalog-identity"}},
        )
        .await
        .unwrap();
    assert!(matches!(
        f.billing
            .reserve_sandbox_window(&f.producer, input.clone())
            .await,
        Err(AppError::Conflict(_))
    ));
    // A replacement under the stable slug must not retarget the old quote.
    let mut replacement = f.service.clone();
    replacement.id = Uuid::new_v4().to_string();
    f.db.collection::<DownstreamService>("downstream_services")
        .insert_one(replacement)
        .await
        .unwrap();
    assert!(matches!(
        f.billing
            .reserve_sandbox_window(&f.producer, input.clone())
            .await,
        Err(AppError::Conflict(_))
    ));
    f.db.collection::<Document>("downstream_services")
        .delete_one(doc! {"_id":&f.service.id})
        .await
        .unwrap();
    assert!(matches!(
        f.billing.reserve_sandbox_window(&f.producer, input).await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    for collection in [WINDOW_COLLECTION, USAGE] {
        assert_eq!(
            f.db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

mod admission;
mod ingestion;
mod policies;
mod raw_custody;
mod raw_delivery_classification;
mod raw_eligibility;
mod raw_finance;
mod raw_golden;
mod raw_mixed_version;
mod raw_owner_registry;
mod raw_readiness;
mod raw_shadow;
mod routes;
mod settings;
mod standing;

mod rates;

#[tokio::test]
async fn stripe_sandbox_admission_persists_usage_tax_for_each_component() {
    let f = fixture("stripe_sandbox_usage_tax").await;
    let before = wallet(&f).await;
    f.db.collection::<Document>(WALLETS).update_one(doc! {"owner_id": &f.owner}, doc! {"$set": {"stripe_enrollment": {
        "stripe_account_id": "acct_fixture", "stripe_customer_id": "cus_fixture", "lago_wallet_id": before.lago_wallet_id,
        "lago_subscription_id": before.lago_subscription_id, "plan_code": "fixture", "livemode": false,
        "usage_verified_until": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(5)),
    }}}).await.unwrap();
    let input = request(&f, 60).await;
    let accepted = f
        .billing
        .reserve_sandbox_window(&f.producer, input)
        .await
        .unwrap();
    let rows =
        f.db.collection::<crate::models::usage_meter::UsageMeterRow>(USAGE);
    assert_eq!(accepted.components.len(), 3);
    for component in accepted.components {
        let usage = rows
            .find_one(doc! {"_id": component.usage_row_id})
            .await
            .unwrap()
            .unwrap();
        let funding = usage.funding.unwrap();
        assert!(funding.tax_accounting);
        assert!(funding.applied_tax.is_some());
    }
}

#[tokio::test]
async fn country_unresolved_sandbox_wallet_share_refuses_and_full_grant_share_admits() {
    let mut f = fixture("sandbox_country_pending").await;
    let input = request(&f, 30).await;
    let mut config = (*f.billing.config).clone();
    config.billing_country_tax.enabled = true;
    f.billing.config = Arc::new(config);
    assert!(
        matches!(f.billing.reserve_sandbox_window(&f.producer,input.clone()).await,
        Err(AppError::BillingProviderUnavailable(ref reason)) if reason=="Billing country tax readiness requires verification")
    );
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    let now = bson::DateTime::now();
    f.db.collection::<Document>("credit_grants").insert_one(doc! {
        "_id":Uuid::new_v4().to_string(),"batch_id":"country-sandbox","recipient_user_id":&f.owner,"target_kind":"selected_users",
        "amount_credits":1000_i64,"amount":Credits::from_whole(1000),"remaining":Credits::from_whole(1000),"reserved":Credits::ZERO,
        "scope":{"all_services":true,"service_ids":[],"service_slugs":[]},"status":"active","issued_ledgered_at":now,
        "granted_by":"admin","terminal_amount":Credits::ZERO,"created_at":now,"updated_at":now,
    }).await.unwrap();
    f.billing
        .reserve_sandbox_window(&f.producer, input)
        .await
        .unwrap();
    assert_eq!(
        wallet(&f).await.reserved_credits,
        Credits::ZERO,
        "all Sandbox components use grant-only funding"
    );
    f.db.drop().await.unwrap();
}

async fn select_payer(f: &Fixture) {
    f.db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{
                "fixture_payer":&f.owner, "standing_low_limit_credits":Credits::from_whole(5)
            }},
        )
        .await
        .unwrap();
}

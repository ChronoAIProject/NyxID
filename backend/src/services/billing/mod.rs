pub mod allowances;
pub mod amounts;
pub mod bill;
pub(crate) mod checkout_profile;
pub mod config;
mod contention;
pub mod country_tax;
#[cfg(test)]
mod diagnostic_tests;
mod diagnostic_text;
mod eligibility;
pub mod funding;
pub mod funding_links;
pub mod grants;
mod hold_conservation;
pub mod invoice_fx;
pub mod invoice_pdf;
pub mod lago_client;
pub mod ledger;
mod llm_bound;
pub mod machine_runtime;
pub mod meter;
pub mod metric_resolution;
pub(crate) mod model_resolution;
pub mod model_tariffs;
pub mod model_usage;
pub mod offers;
pub mod owner_resolver;
pub mod periods;
mod plan_sync;
pub mod pool_attempt;
pub mod pricing;
pub mod profile;
pub mod provisioning;
pub mod purchases;
pub(crate) mod rate_cache;
pub(crate) mod realtime_usage;
pub mod reconcile;
mod reconcile_status;
pub(crate) mod recovery_batch;
pub(crate) mod recovery_indexes;
pub mod refills;
pub mod reservation;
pub mod route_context;
pub mod route_inventory;
mod sandbox_financial_revision;
pub mod sandbox_rates;
pub mod sandbox_runtime;
mod sandbox_runtime_math;
pub mod sandbox_settings;
pub(crate) mod sandbox_standing;
pub(crate) mod sandbox_usage;
pub mod schedules;
pub mod stripe;
pub(crate) mod stuck_requests;
mod targets;
pub mod taxes;
pub mod topup_expiry;
pub mod transfers;
pub(crate) mod usage_checkpoint;
pub(crate) mod usage_comparison;
pub(crate) mod usage_delivery;
pub mod usage_rollup;
pub mod wallet_setup;
pub mod webhook;

use crate::mw::request_trace::model::Billing as BillingPhase;
use std::sync::Arc;

use crate::config::AppConfig;
use crate::db::DbHandle;
use crate::errors::AppResult;
use crate::models::billing_wallet::{BillingWallet, COLLECTION_NAME as BILLING_WALLET};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use lago_client::{LagoApi, LagoClient};
use mongodb::bson::{Document, doc};

pub use crate::models::startup_diagnostic::DiagnosticSeverity;
pub use meter::MeteredProxyContext;
pub use owner_resolver::BillingOwnerResolver;
pub use route_context::{BillingRouteContext, NodeIntent};
pub use route_inventory::BillingIngress;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_APP_NOW: DateTime<Utc>;
}

pub(crate) fn app_now() -> DateTime<Utc> {
    #[cfg(test)]
    if let Ok(now) = TEST_APP_NOW.try_with(|at| *at) {
        return now;
    }
    Utc::now()
}

pub(crate) async fn database_now(db: &mongodb::Database) -> AppResult<DateTime<Utc>> {
    crate::services::transaction_service::durable_database(db)
        .aggregate([doc! {"$documents":[{}]}, doc! {"$project":{"now":"$$NOW"}}])
        .await?
        .try_next()
        .await?
        .and_then(|row| row.get_datetime("now").ok().map(|at| at.to_chrono()))
        .ok_or_else(|| crate::errors::AppError::Internal("Missing database time".into()))
}

#[derive(Clone, Debug)]
pub struct BillingStartupDiagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub technical_details: Option<String>,
    pub summary: String,
    pub detail: String,
    pub remediation: String,
    pub detected_at: DateTime<Utc>,
}

/// Collect billing cutover and provider-rate diagnostics for the admin
/// integrity surface. Keeping the queries here preserves handler/service
/// layering and gives operators actionable failed-document identifiers.
pub async fn startup_diagnostics(
    db: &mongodb::Database,
) -> AppResult<Vec<BillingStartupDiagnostic>> {
    let mut items = crate::services::platform_model_execution::diagnostics(db).await?;
    items.extend(model_resolution::diagnostics(db).await?);
    let mut profiles = db
        .collection::<crate::models::billing_profile::BillingProfile>(
            crate::models::billing_profile::COLLECTION_NAME,
        )
        .find(doc! {"lago_sync_status":"held_tax_guard"})
        .limit(50)
        .await?;
    while let Some(p) = profiles.try_next().await? {
        items.push(BillingStartupDiagnostic{code:format!("billing_profile_tax_guard:{}",p.id),severity:DiagnosticSeverity::Action,technical_details:None,
            summary:"Billing profile sync is held by the tax guard".into(),detail:"Automatic tax management is enabled or the customer tax codes changed during profile sync".into(),
            remediation:"Verify the hold kind: eu_auto_tax is refused before writes; post_write_tax_drift requires verifying/correcting customer taxes in Lago before release. Audited release-tax-guard accepts the current tax baseline; the next sync only compares its own pre/post codes. Profile sync and release never write taxes".into(),detected_at:p.updated_at});
    }

    let migration = db
        .collection::<Document>("billing_migrations")
        .find_one(doc! {
            "_id": exact_migration::BILLING_MARKER,
            "completed_at": { "$exists": false },
        })
        .await?;
    if let Some(marker) = migration {
        let errors = db.collection::<Document>("billing_migration_errors");
        let count = errors.count_documents(doc! {}).await?;
        let keys: Vec<String> = errors
            .find(doc! {})
            .sort(doc! { "_id": 1 })
            .limit(5)
            .await?
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .filter_map(|row| row.get_str("_id").ok().map(str::to_owned))
            .collect();
        let detail = if count == 0 {
            marker
                .get_str("detail")
                .unwrap_or("Migration is running")
                .to_owned()
        } else {
            format!("{count} failed documents; first keys: {}", keys.join(", "))
        };
        items.push(BillingStartupDiagnostic {
            severity: DiagnosticSeverity::Action,
            technical_details: None,
            code: "billing_exact_cutover".into(),
            summary: "Billing cutover is pending".into(),
            detail,
            remediation: "Drain old billing writers and acknowledge the exact-accounting cutover"
                .into(),
            detected_at: marker
                .get_datetime("updated_at")
                .map(|value| value.to_chrono())
                .unwrap_or_else(|_| Utc::now()),
        });
    }
    let rollup = db
        .collection::<Document>("billing_migrations")
        .find_one(doc! {
            "_id": exact_migration::ROLLUP_MARKER,
            "completed_at": { "$exists": false },
        })
        .await?;
    if let Some(marker) = rollup {
        items.push(BillingStartupDiagnostic {
            severity: DiagnosticSeverity::Info,
            technical_details: None,
            code: "billing_rollup_normalization".into(),
            summary: "Billing analytics normalization is in progress".into(),
            detail: marker
                .get_str("detail")
                .unwrap_or("Derived rollups are still being normalized")
                .to_owned(),
            remediation: "Analytics will continue using the legacy-tolerant reduction until normalization completes".into(),
            detected_at: marker
                .get_datetime("updated_at")
                .map(|value| value.to_chrono())
                .unwrap_or_else(|_| Utc::now()),
        });
    }
    let mut repairs = db
        .collection::<Document>(crate::models::billing_plan_sync::CHARGE_COLLECTION)
        .find(doc! {"repair_failed_at":{"$type":"date"}})
        .await?;
    while let Some(repair) = repairs.try_next().await? {
        if let (Ok(id), Ok(plan), Ok(metric), Ok(detected)) = (
            repair.get_str("_id"),
            repair.get_str("plan_code"),
            repair.get_str("metric_code"),
            repair.get_datetime("repair_failed_at"),
        ) {
            let reason = match repair.get_str("repair_reason") {
                Ok("cache_write_failed") => "cache_write_failed",
                _ => "provider_repair_unverified",
            };
            items.push(BillingStartupDiagnostic {
                severity: DiagnosticSeverity::Action,
                technical_details: None,
                code: format!("billing_plan_repair:{id}"),
                summary: "A managed Lago plan charge could not be repaired".into(),
                detail: format!("Plan {plan}; metric {metric}; reason {reason}"),
                remediation: "Check the managed charge and database; automatic retries back off to one day. An explicit price sync resets the retry delay".into(),
                detected_at: detected.to_chrono(),
            });
        }
    }
    let mut rates = db
        .collection::<Document>("billing_rate_diagnostics")
        .find(doc! { "rejected_metrics.0": { "$exists": true } })
        .await?;
    while let Some(rate) = rates.try_next().await? {
        let rejected = rate
            .get_array("rejected_metrics")
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        items.push(BillingStartupDiagnostic {
            severity: DiagnosticSeverity::Action,
            technical_details: None,
            code: "billing_invalid_rates".into(),
            summary: "Some Lago metrics cannot be billed".into(),
            detail: format!("Rejected metrics: {rejected}"),
            remediation: "Correct negative, overflowing or sub-picocredit rates in the Lago plan"
                .into(),
            detected_at: rate
                .get_datetime("updated_at")
                .map(|value| value.to_chrono())
                .unwrap_or_else(|_| Utc::now()),
        });
    }
    if let Some(diagnostic) = db
        .collection::<crate::models::pool_recovery_diagnostic::PoolRecoveryDiagnostic>(
            crate::models::pool_recovery_diagnostic::COLLECTION_NAME,
        )
        .find_one(doc! {"name":"pool_recovery"})
        .await?
    {
        items.push(BillingStartupDiagnostic {
            severity: DiagnosticSeverity::Action,
            technical_details: None,
            code:"billing_pool_recovery".into(),
            summary:"Pool recovery has observed errors".into(),
            detail:format!("{} recovery failures; recent requests: {}", diagnostic.failures,
                diagnostic.samples.iter().map(|failure| format!("{}: {}",failure.request_id.as_deref().unwrap_or("recovery phase"),failure.detail)).collect::<Vec<_>>().join("; ")),
            remediation:"Inspect the affected request's meter, funding holds and settlement intent. Recovery keeps reservations intact and retries on later passes; do not fabricate balance corrections.".into(),
            detected_at:diagnostic.updated_at,
        });
    }
    items.extend(reconcile_status::diagnostics(db).await);
    items.extend(usage_comparison::diagnostics(db).await?);
    items.extend(sandbox_usage::delivery::diagnostics(db).await?);
    items.extend(topup_expiry::unresolved_diagnostics(db).await?);
    items.extend(purchases::diagnostics(db).await?);
    items.extend(hold_conservation::diagnostics(db).await?);
    items.extend(stuck_requests::diagnostics(db).await?);
    let transfers = db.collection::<crate::models::billing_credit_transfer::BillingCreditTransfer>(
        crate::models::billing_credit_transfer::COLLECTION_NAME,
    );
    let now = Utc::now();
    let mut stuck=transfers.find(doc! {"$or":[{"status":"manual_review_required"},
        {"status":{"$in":["source_held","provider_committed"]},"$or":[{"recovery_attempts":{"$gte":5}},{"created_at":{"$lte":mongodb::bson::DateTime::from_chrono(now-chrono::Duration::minutes(30))}}]}]})
        .limit(50).await?;
    while let Some(transfer) = stuck.try_next().await? {
        items.push(BillingStartupDiagnostic {
            severity: DiagnosticSeverity::Action,
            technical_details: None,
            code:"billing_credit_transfer_recovery".into(),summary:"Credit transfer needs operator attention".into(),
            detail:format!("Transfer {} ({:?}), {} recovery attempts",transfer.id,transfer.status,transfer.recovery_attempts),
            remediation:"Inspect the immutable provider receipt and the wallet holds. Resolve recovery before releasing funds.".into(),
            detected_at:transfer.updated_at,
        });
    }
    let mut blocked=db.collection::<crate::models::billing_transferred_purchase_lot::BillingTransferredPurchaseLot>(
        crate::models::billing_transferred_purchase_lot::COLLECTION_NAME)
        .find(doc! {"expiry_blocked_at":{"$type":"date"},"$expr":{"$lt":["$expired_credits","$amount"]}}).limit(50).await?;
    while let Some(lot) = blocked.try_next().await? {
        items.push(BillingStartupDiagnostic {
            severity: DiagnosticSeverity::Action,
            technical_details: None,
            code: "billing_transferred_purchase_expiry".into(),
            summary: "Transferred purchase expiry is blocked".into(),
            detail: format!(
                "Transferred purchase lot {} for owner {}",
                lot.id, lot.owner_id
            ),
            remediation:
                "Restore the targeted expiry provider capability and verify purchase provenance."
                    .into(),
            detected_at: lot.expiry_blocked_at.unwrap_or(now),
        });
    }
    Ok(items)
}

#[derive(Clone)]
pub struct BillingService {
    db: DbHandle,
    sandbox_debit_retry: Arc<std::sync::Mutex<Option<tokio::time::Instant>>>,
    config: Arc<AppConfig>,
    owner_resolver: BillingOwnerResolver,
    lago: Option<Arc<dyn LagoApi>>,
    stripe: Option<stripe::Stripe>,
    #[cfg(test)]
    pub(crate) settlement_gate: Option<Arc<SettlementGate>>,
    #[cfg(test)]
    pub(crate) before_send_gate: Option<Arc<SettlementGate>>,
}

#[cfg(test)]
pub(crate) struct SettlementGate {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Semaphore,
    pub fail: bool,
    pub used: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl SettlementGate {
    async fn wait(&self) -> AppResult<()> {
        if !self.used.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
            if self.fail {
                return Err(crate::errors::AppError::Internal(
                    "Settlement fixture failure".into(),
                ));
            }
        }
        Ok(())
    }
}

impl BillingService {
    pub fn new(db: DbHandle, config: Arc<AppConfig>) -> Self {
        let stripe = config
            .billing_stripe_purchases
            .clone()
            .and_then(
                |settings| match stripe::Stripe::new(settings, &config.frontend_url) {
                    Ok(client) => Some(client.with_country_tax(
                        config.billing_country_tax.clone(),
                        config.billing_rate_cache_ttl_secs,
                    )),
                    Err(error) => {
                        tracing::error!(%error, "Stripe billing configuration is incomplete");
                        None
                    }
                },
            );
        let lago = match (&config.lago_api_url, &config.lago_api_key) {
            (Some(url), Some(key)) => match LagoClient::new(url.clone(), key.clone()) {
                Ok(client) => Some(Arc::new(
                    client
                        .with_payment_provider_code(config.lago_payment_provider_code.clone())
                        .with_credit_period_config(
                            stripe.as_ref().map(stripe::Stripe::credit_period_config),
                        )
                        .with_wallet_transfers(config.lago_wallet_transfer_v1),
                ) as Arc<dyn LagoApi>),
                Err(error) => {
                    tracing::warn!(error = %error, "Lago billing client is not configured");
                    None
                }
            },
            _ => None,
        };

        Self {
            db: db.clone(),
            sandbox_debit_retry: Arc::default(),
            config,
            stripe,
            owner_resolver: BillingOwnerResolver::new(db),
            lago,
            #[cfg(test)]
            settlement_gate: None,
            #[cfg(test)]
            before_send_gate: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_lago(
        db: DbHandle,
        config: Arc<AppConfig>,
        lago: Arc<dyn LagoApi>,
    ) -> Self {
        Self {
            db: db.clone(),
            sandbox_debit_retry: Arc::default(),
            config,
            owner_resolver: BillingOwnerResolver::new(db),
            lago: Some(lago),
            stripe: None,
            settlement_gate: None,
            before_send_gate: None,
        }
    }

    pub fn owner_resolver(&self) -> &BillingOwnerResolver {
        &self.owner_resolver
    }

    pub(crate) fn rate_cache_ttl_secs(&self) -> u64 {
        self.config.billing_rate_cache_ttl_secs
    }

    // Only a net wallet charge requires tax readiness. Reuse the same
    // caches as admission without opening a meter or reserving any money.
    pub(crate) async fn workspace_tax_profile(
        &self,
        wallet: &BillingWallet,
    ) -> AppResult<crate::models::billing_tax_profile::BillingTaxProfile> {
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured(
                "Organization billing is unavailable".into(),
            )
        })?;
        purchases::ensure_usage_period(&self.db, lago, wallet).await?;
        let ttl = self.rate_cache_ttl_secs();
        let profile = taxes::ensure_fresh(&self.db, lago, wallet, ttl).await?;
        if self.config.billing_country_tax.enabled {
            return country_tax::require_ready_profile(&self.db, wallet, ttl).await;
        }
        Ok(profile)
    }

    pub(crate) async fn workspace_billing_ready(&self, owner: &str) -> AppResult<bool> {
        if !self.billing_enabled() || self.config.billing_fail_closed || self.lago.is_none() {
            return Ok(false);
        }
        let Some(org) = self
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id":owner,"user_type":"org","is_active":true})
            .await?
        else {
            return Ok(false);
        };
        crate::services::feature_flag_service::billing_recipient_rollout_enabled(&self.db, &org)
            .await
    }

    pub fn billing_enabled(&self) -> bool {
        self.config.billing_enabled
    }

    pub(crate) fn llm_body_limit(&self) -> usize {
        self.config.llm_max_body_size
    }

    pub fn resale_enabled(&self) -> bool {
        self.config.billing_resale_enabled
    }

    pub fn lago_configured(&self) -> bool {
        self.lago.is_some()
    }

    pub fn lago_client(&self) -> Option<Arc<dyn LagoApi>> {
        self.lago.clone()
    }

    pub async fn sync_service_price(
        &self,
        service: &crate::models::downstream_service::DownstreamService,
    ) -> AppResult<bool> {
        let Some(lago) = self.lago.as_deref() else {
            if let Some(pricing) = service
                .billing
                .as_ref()
                .and_then(|billing| billing.platform_pricing.as_ref())
            {
                pricing::set_sync_state(
                    &self.db,
                    &service.id,
                    &pricing.lago_metric_code,
                    &pricing.credits_per_unit,
                    crate::models::service_billing::PricingSyncStatus::Failed,
                    Some("Lago is not configured; the reconcile sweep will retry"),
                )
                .await?;
            }
            for (field, lane) in [
                (
                    "byok_pricing",
                    service
                        .billing
                        .as_ref()
                        .and_then(|b| b.byok_pricing.as_ref()),
                ),
                (
                    "platform_key_pricing",
                    service
                        .billing
                        .as_ref()
                        .and_then(|b| b.platform_key_pricing.as_ref()),
                ),
            ] {
                if let Some(lane) = lane {
                    let paths =
                        std::iter::once((
                            format!("billing.{field}"),
                            lane.metric,
                            &lane.credits_per_unit,
                            &lane.lago_metric_code,
                        ))
                        .chain(lane.components.iter().enumerate().map(
                            |(index, component)| {
                                (
                                    format!("billing.{field}.components.{index}"),
                                    component.metric,
                                    &component.credits_per_unit,
                                    &component.lago_metric_code,
                                )
                            },
                        ));
                    for (path, metric, price, code) in paths {
                        self.db.collection::<crate::models::downstream_service::DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
                            .update_one(mongodb::bson::doc! { "_id": &service.id,
                                format!("{path}.lago_metric_code"): code,
                                format!("{path}.credits_per_unit"): price,
                                format!("{path}.metric"): mongodb::bson::to_bson(&metric).expect("metric serialization"),
                            }, mongodb::bson::doc! { "$set": {
                                format!("{path}.sync_status"): "failed",
                                format!("{path}.sync_error"): "Lago is not configured; the reconcile sweep will retry",
                            } }).await?;
                    }
                }
            }
            return Ok(false);
        };
        pricing::sync_service_price(&self.db, lago, &self.config.lago_plan_code, service).await
    }

    pub fn spawn_refresh_worker(&self) {
        if !self.config.billing_enabled {
            return;
        }
        webhook::spawn_refresh_worker(self.db.clone(), self.lago.clone());
        funding_links::spawn(self.db.clone(), self.lago.clone());
    }

    pub fn reconciler(&self) -> reconcile::BillingReconciler {
        reconcile::BillingReconciler::new(self.db.clone(), self.lago.clone(), self.config.clone())
            .with_runtime(self)
    }

    /// Overdraft cap for newly provisioned wallets: the global admin default,
    /// else `BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS`.
    async fn default_overdraft_cap(&self) -> AppResult<i64> {
        let global = config::load_settings(&self.db).await?;
        Ok(config::effective_overdraft_cap(
            global.as_ref(),
            self.config.billing_default_overdraft_cap_credits,
        )
        .0)
    }

    pub async fn sync_profile(
        &self,
        owner_id: &str,
    ) -> AppResult<Option<crate::models::billing_profile::BillingProfile>> {
        let wallet = self.get_wallet(owner_id).await?;
        let Some(lago) = self.lago.as_deref() else {
            return profile::get(&self.db, owner_id).await;
        };
        let value = profile::sync(
            &self.db,
            lago,
            self.stripe.as_ref(),
            owner_id,
            wallet.as_ref(),
        )
        .await?;
        if let Some(key) = crate::services::audit_service::audit_chain_hmac_key() {
            let _ = country_tax::reconcile_owner(
                &self.db,
                lago,
                owner_id,
                &self.config.billing_country_tax,
                key,
                self.config.billing_rate_cache_ttl_secs,
            )
            .await;
        }
        Ok(value)
    }

    pub async fn get_wallet(&self, owner_id: &str) -> AppResult<Option<BillingWallet>> {
        provisioning::get_wallet(&self.db, owner_id).await
    }

    pub async fn ensure_wallet(
        &self,
        owner_id: &str,
    ) -> AppResult<provisioning::ProvisionedWallet> {
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured(
                "Lago client is not configured".to_string(),
            )
        })?;
        // Existing wallets return before the settings read, but never before the
        // exact-accounting cutover fence that `ensure_owner_wallet` applies.
        exact_migration::require_ready(&self.db).await?;
        if let Some(wallet) = provisioning::get_wallet(&self.db, owner_id).await? {
            return Ok(provisioning::ProvisionedWallet {
                wallet,
                created: false,
            });
        }
        let cap = self.default_overdraft_cap().await?;
        let provisioned = provisioning::ensure_owner_wallet(
            &self.db,
            lago,
            owner_id,
            provisioning::WalletProvisioningOptions {
                plan_code: &self.config.lago_plan_code,
                default_overdraft_cap_credits: cap,
                tax_cache_ttl_secs: self.config.billing_rate_cache_ttl_secs,
            },
        )
        .await?;
        if let Some(key) = crate::services::audit_service::audit_chain_hmac_key() {
            let _ = country_tax::reconcile_owner(
                &self.db,
                lago,
                owner_id,
                &self.config.billing_country_tax,
                key,
                self.config.billing_rate_cache_ttl_secs,
            )
            .await;
        }
        Ok(provisioned)
    }

    /// Explicit organization wallet setup may repair a legacy missing
    /// subscription. Reads and ordinary provisioning keep their existing path.
    pub async fn ensure_org_wallet_subscription(
        &self,
        wallet: &BillingWallet,
    ) -> AppResult<BillingWallet> {
        if wallet
            .lago_subscription_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        {
            return Ok(wallet.clone());
        }
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Lago client is not configured".into())
        })?;
        let subscription = lago
            .ensure_subscription(&wallet.lago_customer_id, &self.config.lago_plan_code)
            .await?;
        taxes::repair_subscription(&self.db, wallet, &subscription).await?;
        self.get_wallet(&wallet.owner_id).await?.ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Billing wallet no longer exists".into())
        })
    }

    #[cfg(test)]
    pub async fn create_topup_checkout(
        &self,
        owner_id: &str,
        amount_credits: i64,
        idempotency_key: &str,
    ) -> AppResult<provisioning::TopUpCheckout> {
        self.create_topup_checkout_with_actor(owner_id, amount_credits, idempotency_key, None)
            .await
    }

    pub async fn create_topup_checkout_for_actor(
        &self,
        owner_id: &str,
        amount_credits: i64,
        idempotency_key: &str,
        actor: &str,
    ) -> AppResult<provisioning::TopUpCheckout> {
        self.create_topup_checkout_with_actor(
            owner_id,
            amount_credits,
            idempotency_key,
            Some(actor),
        )
        .await
    }

    async fn create_topup_checkout_with_actor(
        &self,
        owner_id: &str,
        amount_credits: i64,
        idempotency_key: &str,
        actor: Option<&str>,
    ) -> AppResult<provisioning::TopUpCheckout> {
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured(
                "Lago client is not configured".to_string(),
            )
        })?;
        // Existing checkout replays retain their immutable provider inputs and
        // bypass the profile gate. Refusals never reserve an idempotency key.
        let key = provisioning::normalize_idempotency_key(idempotency_key)?;
        let existing = self.db.collection::<crate::models::billing_topup_session::BillingTopUpSession>(
            crate::models::billing_topup_session::COLLECTION_NAME)
            .find_one(doc! {"_id":provisioning::deterministic_topup_session_id(owner_id,&key),"owner_id":owner_id}).await?;
        let wallet = self.get_wallet(owner_id).await?;
        let bypass_profile = if let Some(existing) = &existing {
            if existing.amount_credits != amount_credits {
                return Err(crate::errors::AppError::Conflict(
                    "idempotency_key was already used with a different amount_credits".into(),
                ));
            }
            existing.payment_url.is_some()
                || existing.paid_at.is_some()
                || existing.stripe_purchase.as_ref().is_some_and(|p| {
                    p.checkout_session_id.is_some()
                        || p.expired
                        || p.async_failed
                        || Utc::now() >= p.checkout_expires_at
                })
        } else {
            provisioning::validate_new_topup_amount(amount_credits)?;
            if wallet
                .as_ref()
                .is_some_and(|w| w.stripe_enrollment.is_some())
            {
                purchases::quote_subtotal(self.stripe_client()?, amount_credits)?;
            }
            false
        };
        if !bypass_profile && profile::get(&self.db, owner_id).await?.is_some() {
            let provisioned = self.ensure_wallet(owner_id).await?;
            profile::checkout_ready(
                &self.db,
                lago,
                self.stripe.as_ref(),
                owner_id,
                &provisioned.wallet,
                !provisioned.created,
            )
            .await?;
        }
        if let Some(wallet) = self.get_wallet(owner_id).await?
            && wallet.stripe_enrollment.is_some()
        {
            let context = if existing.is_none() && self.config.billing_stripe_checkout_buyer_details
            {
                purchases::CheckoutProfileContext {
                    version: crate::models::billing_topup_session::StripeCheckoutParamsVersion::BuyerDetailsV1,
                    profile_version: Some(profile::get(&self.db, owner_id).await?.map_or(0, |p|p.version)),
                    actor,
                }
            } else {
                purchases::CheckoutProfileContext::default()
            };
            return purchases::create(
                &self.db,
                lago,
                self.stripe_client()?,
                &wallet,
                amount_credits,
                idempotency_key,
                context,
            )
            .await;
        }
        let cap = self.default_overdraft_cap().await?;
        provisioning::create_topup_checkout(
            &self.db,
            lago,
            owner_id,
            provisioning::WalletProvisioningOptions {
                plan_code: &self.config.lago_plan_code,
                default_overdraft_cap_credits: cap,
                tax_cache_ttl_secs: self.config.billing_rate_cache_ttl_secs,
            },
            amount_credits,
            idempotency_key,
        )
        .await
    }

    fn stripe_client(&self) -> AppResult<&stripe::Stripe> {
        self.stripe.as_ref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Stripe billing is unavailable".into())
        })
    }

    pub fn stripe_purchase_offer(
        &self,
        wallet: &BillingWallet,
    ) -> Option<purchases::PurchaseOffer> {
        let enrollment = wallet.stripe_enrollment.as_ref()?;
        let stripe = self.stripe.as_ref()?;
        (enrollment.stripe_account_id == stripe.settings.account_id
            && enrollment.livemode == stripe.settings.mode.livemode())
        .then(|| purchases::offer(stripe))
    }

    pub async fn enroll_stripe_wallet(
        &self,
        owner_id: &str,
        customer_id: &str,
        actor: &crate::services::audit_service::AuditActor,
        audit_key: &[u8],
    ) -> AppResult<()> {
        let stripe = self.stripe_client()?;
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Lago client is not configured".into())
        })?;
        let wallet = self
            .get_wallet(owner_id)
            .await?
            .ok_or_else(|| crate::errors::AppError::NotFound("Billing wallet not found".into()))?;
        purchases::enroll_wallet(
            &self.db,
            lago,
            stripe,
            wallet,
            customer_id,
            actor,
            audit_key,
        )
        .await
    }

    pub async fn stripe_portal(&self, owner_id: &str) -> AppResult<String> {
        let stripe = self.stripe_client()?;
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Lago client is not configured".into())
        })?;
        let wallet = self
            .get_wallet(owner_id)
            .await?
            .ok_or_else(|| crate::errors::AppError::NotFound("Billing wallet not found".into()))?;
        let customer_id = purchases::verify_wallet(lago, stripe, &wallet).await?;
        stripe.portal(owner_id, &customer_id).await
    }

    pub async fn stripe_reversals(
        &self,
        order_id: &str,
    ) -> AppResult<Vec<crate::models::billing_topup_session::StripeReversal>> {
        purchases::reversals::list(&self.db, order_id).await
    }

    pub async fn resolve_stripe_reversal(
        &self,
        order_id: &str,
        provider_id: &str,
        resolution: purchases::reversals::Resolution,
        actor: &crate::services::audit_service::AuditActor,
        audit_key: &[u8],
    ) -> AppResult<()> {
        let stripe = self.stripe_client()?;
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Lago client is not configured".into())
        })?;
        purchases::reversals::resolve(
            &self.db,
            lago,
            stripe,
            order_id,
            provider_id,
            resolution,
            purchases::reversals::ReversalAudit {
                actor,
                key: audit_key,
            },
        )
        .await
    }

    pub async fn stripe_purchase_document(
        &self,
        owner_id: &str,
        order_id: &str,
    ) -> AppResult<String> {
        purchases::document(&self.db, self.stripe_client()?, owner_id, order_id).await
    }

    pub async fn acknowledge_stripe_finance_correction(
        &self,
        order_id: &str,
        provider_id: &str,
        input: purchases::reversals::FinanceCorrection,
        actor: &crate::services::audit_service::AuditActor,
        audit_key: &[u8],
    ) -> AppResult<()> {
        purchases::reversals::acknowledge_finance_correction(
            &self.db,
            order_id,
            provider_id,
            input,
            actor,
            audit_key,
        )
        .await
    }

    pub async fn stripe_billing_webhook(
        &self,
        signature: &str,
        body: &[u8],
        audit_key: &[u8],
    ) -> AppResult<()> {
        let lago = self.lago.as_deref().ok_or_else(|| {
            crate::errors::AppError::BillingNotConfigured("Lago client is not configured".into())
        })?;
        purchases::handle_event(
            &self.db,
            lago,
            self.stripe_client()?,
            signature,
            body,
            audit_key,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) fn with_stripe(mut self, stripe: stripe::Stripe) -> Self {
        self.stripe = Some(stripe.with_country_tax(
            self.config.billing_country_tax.clone(),
            self.config.billing_rate_cache_ttl_secs,
        ));
        self
    }

    pub async fn open(&self, ctx: &BillingRouteContext) -> AppResult<MeteredProxyContext> {
        if ctx.managed_billing.is_some() || ctx.managed_admission.is_some() {
            return Err(crate::errors::AppError::BillingNotConfigured(
                "Managed execution requires its validated admission".into(),
            ));
        }
        self.open_with_requirement(ctx, false).await
    }

    /// Paid push channels cannot fall back to uncharged provider activity when
    /// billing is enabled but its catalog price, wallet, or provider is missing.
    pub async fn open_required(&self, ctx: &BillingRouteContext) -> AppResult<MeteredProxyContext> {
        if ctx.managed_billing.is_some() || ctx.managed_admission.is_some() {
            return Err(crate::errors::AppError::BillingNotConfigured(
                "Managed execution requires its validated admission".into(),
            ));
        }
        self.open_with_requirement(ctx, true).await
    }

    pub(crate) async fn open_managed(
        &self,
        ctx: &BillingRouteContext,
    ) -> AppResult<MeteredProxyContext> {
        crate::services::managed_execution_service::validate_route(ctx)?;
        if ctx.managed_admission.is_none()
            || (!self.config.billing_enabled && ctx.workspace.is_none())
        {
            return Err(crate::errors::AppError::BillingNotConfigured(
                "Managed execution requires enabled billing and durable admission".into(),
            ));
        }
        self.open_with_requirement(ctx, true).await
    }

    /// The priced catalog operation an HTTP request selects. The service's
    /// active endpoints are read only when billing is enabled and the selected
    /// lane prices operations, so other requests cost no extra query.
    pub async fn http_operation(
        &self,
        ctx: &BillingRouteContext,
        method: &str,
        path: &str,
    ) -> AppResult<Option<String>> {
        let Some(service_id) = ctx.catalog_service_id.as_deref() else {
            return Ok(None);
        };
        if !self.config.billing_enabled || !ctx.prices_operations() {
            return Ok(None);
        }
        let path = crate::services::proxy_authorization::CanonicalPath::from_rest_decoded(path)?;
        let endpoints =
            crate::services::service_endpoint_service::list_endpoints(&self.db, service_id).await?;
        Ok(crate::services::tool_publication_service::active_operation(
            &endpoints, method, &path,
        ))
    }

    async fn open_with_requirement(
        &self,
        ctx: &BillingRouteContext,
        required: bool,
    ) -> AppResult<MeteredProxyContext> {
        use crate::errors::AppError;
        let Some(payer) = ctx.workspace.as_ref() else {
            let open = Box::pin(self.try_open(ctx, required));
            if let Some(cleanup) = &ctx.cleanup {
                return tokio::time::timeout_at(cleanup.funding_deadline, open)
                    .await
                    .map_err(|_| {
                        AppError::BillingProviderUnavailable("Operation funding timed out".into())
                    })?;
            }
            return open.await;
        };
        Box::pin(payer.check_route(&self.db, ctx)).await?;
        let result = if !self.config.billing_enabled || self.lago.is_none() {
            Err(AppError::BillingNotConfigured(
                "Organization billing is unavailable".into(),
            ))
        } else {
            Box::pin(self.try_open(ctx, required)).await
        };
        if let Err(
            error @ (AppError::BillingProviderUnavailable(_)
            | AppError::BillingNotConfigured(_)
            | AppError::PlanEntitlementRequired(_)),
        ) = &result
            && !payer.waiting(&self.db).await?
        {
            if self.config.billing_enabled
                && self.lago.is_some()
                && ctx.ingress == BillingIngress::Mcp
                && ctx.assistant_source.as_deref() != Some("model")
                && matches!(
                    error,
                    AppError::PlanEntitlementRequired(_) | AppError::BillingNotConfigured(_)
                )
                && provisioning::get_wallet(&self.db, payer.owner())
                    .await?
                    .and_then(|wallet| wallet.lago_subscription_id)
                    .is_some_and(|s| !s.is_empty())
            {
                return Err(AppError::Forbidden("This tool is unavailable for the organization. Continue without it if possible.".into()));
            }
            Box::pin(crate::services::guild::credit::refusal(
                &self.db, ctx, error, None,
            ))
            .await?;
        }
        result
    }

    async fn try_open(
        &self,
        ctx: &BillingRouteContext,
        required: bool,
    ) -> AppResult<MeteredProxyContext> {
        let model_paid = ctx.model_tariff.as_ref().is_some_and(|t| t.paid());
        let required = required || model_paid;
        if model_paid && (!self.config.billing_enabled || self.lago.is_none()) {
            return Err(model_tariffs::unavailable(
                "billing_disabled_or_unconfigured",
            ));
        }
        if ctx.model_tariff.is_none()
            && ctx
                .platform_specs()
                .any(|(metric, _)| metric.requires_model_evidence())
        {
            return Err(crate::errors::AppError::BillingNotConfigured(
                "Strict model units require a complete model tariff".into(),
            ));
        }
        if ctx
            .platform_specs()
            .any(|(metric, _)| metric.is_runtime_allocation())
        {
            return Err(crate::errors::AppError::BillingNotConfigured(
                "Runtime allocation pricing requires dedicated prepaid window admission".into(),
            ));
        }
        let organization_paid =
            ctx.org_channel_guest.is_some() || ctx.workspace.is_some() || ctx.cleanup.is_some();
        if let Some(workspace) = &ctx.workspace {
            if !self.config.billing_enabled
                || self.lago.is_none()
                || ctx.org_channel_guest.is_some()
                || ctx.public_admission.is_some()
            {
                return Err(crate::errors::AppError::BillingNotConfigured(
                    "Organization work requires active billing".into(),
                ));
            }

            if let Err(error) = crate::services::org_channel_service::budget::require_wallet(
                &self.db,
                workspace.owner(),
            )
            .await
            {
                Box::pin(crate::services::guild::credit::wallet_refusal(
                    &self.db, ctx, &error,
                ))
                .await?;
                return Err(error);
            }
        }
        if let Some(guest) = &ctx.org_channel_guest {
            if !self.config.billing_enabled || self.lago.is_none() {
                return Err(crate::errors::AppError::BillingNotConfigured(
                    "Organization channel guests require active billing".into(),
                ));
            }
            crate::services::org_channel_service::budget::require_payer(&self.db, guest).await?;
        }
        let public = ctx.public_admission.is_some();
        let managed = ctx.managed_admission.is_some();
        if public && (!required || !self.config.billing_enabled || ctx.pool_attempt.is_some()) {
            return Err(crate::errors::AppError::BillingProviderUnavailable(
                "Public funding requires enabled billing".into(),
            ));
        }
        if required && self.config.billing_enabled {
            ctx.require_platform_price()?;
            if self.lago.is_none() {
                return Err(crate::errors::AppError::BillingNotConfigured(
                    if managed { "Managed execution requires a configured billing provider" } else {
                        "The billing provider (Lago) is not configured; configure Lago before enabling paid channels"
                    }.into(),
                ));
            }
        }
        let mut charging_wallet = None;
        let ctx = if self.config.billing_enabled {
            // Staged rollout: charging applies only to owners covered by the
            // billing feature flag. Everyone else is metered for
            // observability but never charged on either layer.
            let rollout_timer = BillingPhase::Rollout.start();
            let rollout_enabled = if (required && !managed) || organization_paid {
                // Autonomous channels have a persisted owner but no acting
                // organization member. Use the owner's rollout baseline.
                let owner = self
                    .db
                    .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
                    .find_one(doc! {"_id": &ctx.billing_owner_id})
                    .await?
                    .ok_or_else(|| {
                        crate::errors::AppError::BillingNotConfigured(
                            "Channel billing owner is unavailable".into(),
                        )
                    })?;
                crate::services::feature_flag_service::billing_recipient_rollout_enabled(
                    &self.db, &owner,
                )
                .await?
            } else {
                crate::services::feature_flag_service::billing_rollout_enabled(
                    &self.db,
                    &ctx.billing_owner_id,
                    &ctx.actor_user_id,
                )
                .await?
            };
            drop(rollout_timer);
            // Platform charging is an admin opt-in per service: services
            // without billing.platform_billable stay free (metered only),
            // so BYOK and unconfigured services never draw from wallets.
            let platform_billable = if rollout_enabled && ctx.service_platform_billable {
                charging_wallet = BillingPhase::Wallet
                    .measure(self.wallet_for_charging(&ctx.billing_owner_id, organization_paid))
                    .await?;
                let chargeable = charging_wallet.is_some();
                if ctx.workspace.is_some() && !chargeable {
                    let error = crate::errors::AppError::BillingNotConfigured(
                        "The organization needs a billing wallet and subscription".into(),
                    );
                    Box::pin(crate::services::guild::credit::refusal(
                        &self.db, ctx, &error, None,
                    ))
                    .await?;
                    return Err(error);
                }
                if (required || organization_paid) && !chargeable {
                    return Err(crate::errors::AppError::BillingNotConfigured(
                        if managed { "Managed execution requires a provisioned billing wallet and subscription" } else {
                            "A provisioned Lago billing wallet and subscription are required for paid channels, including grant or allowance funding"
                        }.into(),
                    ));
                }
                chargeable
            } else {
                false
            };
            if ctx.workspace.is_some() && !rollout_enabled {
                return Err(crate::errors::AppError::BillingNotConfigured(
                    "Organization billing is unavailable".into(),
                ));
            }
            if (organization_paid && !rollout_enabled)
                || ((public || managed || model_paid) && (!rollout_enabled || !platform_billable))
            {
                return Err(crate::errors::AppError::BillingProviderUnavailable(
                    "Required execution funding is unavailable".into(),
                ));
            }
            let mut ctx = ctx.clone();
            if !rollout_enabled {
                ctx.resale = None;
            }
            ctx.with_platform_metering(platform_billable)
        } else {
            ctx.clone()
        };

        // Retried callers reuse the original meter rows and, critically, do
        // not acquire a second wallet/grant/allowance reservation. The unique
        // transaction-id index remains the concurrent-race backstop in
        // `meter::open`.
        if self.config.billing_enabled
            && let Some(funded) = BillingPhase::Meter
                .measure(meter::complete_meter_funding(&self.db, &ctx))
                .await?
        {
            return Ok(MeteredProxyContext::from_route(&ctx).with_funding(funded));
        }

        let reservation = if self.config.billing_enabled {
            let result = reservation::gate_and_reserve_with_wallet(
                &self.db,
                self.lago.as_deref(),
                &ctx,
                self.config.billing_fail_closed,
                self.config.billing_rate_cache_ttl_secs,
                self.config.billing_country_tax.enabled,
                charging_wallet,
            )
            .await;
            if result.is_err()
                && let Some(funded) = BillingPhase::Meter
                    .measure(meter::complete_meter_funding(&self.db, &ctx))
                    .await?
            {
                return Ok(MeteredProxyContext::from_route(&ctx).with_funding(funded));
            }
            result?
        } else {
            None
        };
        if (required || organization_paid)
            && self.config.billing_enabled
            && ctx.has_billable_layers()
            && reservation.is_none()
        {
            return Err(crate::errors::AppError::BillingNotConfigured(
                if managed {
                    "Managed execution could not reserve funding"
                } else {
                    "Channel billing could not reserve funding"
                }
                .into(),
            ));
        }
        if reservation.is_some() {
            // All funded admission holds and meter rows committed together.
            // Recovery owns their durable usage intent after this handoff.
            return Ok(MeteredProxyContext::from_route(&ctx)
                .with_funding(true)
                .with_fresh(reservation.as_ref().is_some_and(|r| !r.layers.is_empty())));
        }
        BillingPhase::Meter
            .measure(meter::open(&self.db, &ctx, None))
            .await
    }

    async fn wallet_for_charging(
        &self,
        owner_id: &str,
        org_guest: bool,
    ) -> AppResult<Option<BillingWallet>> {
        if !org_guest {
            if self.lago.is_some() {
                let provisioned = self.ensure_wallet(owner_id).await?;
                if !provisioned.created {
                    return Ok(Some(provisioned.wallet).filter(|wallet| {
                        wallet
                            .lago_subscription_id
                            .as_deref()
                            .is_some_and(|id| !id.is_empty())
                    }));
                }
            } else {
                if self.config.billing_fail_closed {
                    return Err(crate::errors::AppError::BillingNotConfigured(
                        "Lago client is not configured".to_string(),
                    ));
                }
                tracing::warn!(
                    owner_id,
                    "Billing is enabled but Lago is not configured; continuing without wallet provisioning"
                );
            }
        }

        // Guests never provision. A newly created wallet may have changed
        // during provider reconciliation, so read it back in that case too.
        Ok(self
            .db
            .collection::<BillingWallet>(BILLING_WALLET)
            .find_one(doc! {
                "owner_id": owner_id,
                "lago_subscription_id": { "$type": "string", "$ne": "" },
            })
            .await?)
    }

    pub(crate) fn stream_checkpoints(
        &self,
        metered: &MeteredProxyContext,
        eligible: bool,
    ) -> usage_checkpoint::StreamCheckpoints {
        usage_checkpoint::StreamCheckpoints::new(
            &self.db,
            metered,
            eligible && self.config.billing_enabled && self.lago.is_some(),
            self.config.billing_reservation_abandon_secs,
        )
    }

    pub(crate) async fn mark_realtime_forwarded(
        &self,
        metered: &MeteredProxyContext,
        eligible: bool,
        use_reported_usage: bool,
    ) -> AppResult<Option<realtime_usage::Session>> {
        if eligible
            && self.config.billing_enabled
            && self.lago.is_some()
            && metered.funded
            && metered
                .route
                .as_ref()
                .is_some_and(|route| route.model_tariff.is_none())
        {
            let session = realtime_usage::start(&self.db, metered, use_reported_usage).await?;
            #[cfg(test)]
            if let Some(gate) = &self.before_send_gate {
                gate.wait().await?;
            }
            Ok(Some(session))
        } else {
            self.mark_forwarded(metered).await?;
            Ok(None)
        }
    }

    pub async fn mark_forwarded(&self, metered: &MeteredProxyContext) -> AppResult<()> {
        meter::mark_forwarded(&self.db, metered).await?;
        #[cfg(test)]
        if let Some(gate) = &self.before_send_gate {
            gate.wait().await?;
        }
        Ok(())
    }

    pub async fn settle(
        &self,
        metered: &MeteredProxyContext,
        platform: crate::models::service_billing::PlatformUsage,
        resale: Option<crate::models::service_billing::ResaleUsage>,
        model: Option<String>,
    ) -> AppResult<()> {
        #[cfg(test)]
        if let Some(gate) = &self.settlement_gate {
            gate.wait().await?;
        }
        meter::settle(&self.db, metered, platform, resale, model).await
    }

    pub(crate) async fn settle_deferred(
        &self,
        metered: &MeteredProxyContext,
        platform: crate::models::service_billing::PlatformUsage,
        resale: Option<crate::models::service_billing::ResaleUsage>,
        model: Option<String>,
    ) -> AppResult<()> {
        let billing_request_id = metered
            .route
            .as_ref()
            .map(|route| route.billing_request_id.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let persisted =
            meter::persist_settlement_intent(&self.db, metered, platform, resale, model).await?;
        let db = self.db.clone();
        #[cfg(test)]
        let gate = self.settlement_gate.clone();
        crate::services::shutdown::process().spawn_cleanup(async move {
            #[cfg(test)]
            if let Some(gate) = gate
                && gate.wait().await.is_err()
            {
                return;
            }
            if meter::settle_persisted(&db, persisted).await.is_err() {
                tracing::warn!(
                    billing_request_id,
                    "Failed to settle usage meter row; durable retry recorded"
                );
            }
        });
        Ok(())
    }

    pub async fn fail(&self, metered: &MeteredProxyContext, reason: &str) -> AppResult<()> {
        meter::fail(&self.db, metered, reason).await
    }

    /// A private sender fence proved that the operation was never sent. Undo
    /// pre-send bookkeeping before releasing its reservation; transport errors
    /// and cancellation after dispatch must use the ordinary settlement path.
    pub(crate) fn reject_before_send<'a>(
        &'a self,
        metered: &'a MeteredProxyContext,
        reason: &'a str,
        previously_dispatched: bool,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            if previously_dispatched {
                return self.fail(metered, reason).await;
            }
            meter::reject_before_send(&self.db, metered, reason).await
        })
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use chrono::Utc;
    use mongodb::bson::doc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    use crate::errors::AppResult;
    use crate::models::billing_rate_cache::BillingRateCache;
    use crate::models::billing_wallet::{BillingWallet, CollectionState, PlanKind};
    use crate::models::service_billing::{BillingMetric, ServiceBilling};
    use crate::models::usage_meter::{BillingLayer, CredentialClass, UsageMeterRow};
    use crate::services::billing::lago_client::{
        Entitlement, LagoAck, LagoError, LagoEvent, LagoUsage, LagoWallet, OwnerProvisionInput,
    };
    use crate::services::billing::{
        BillingIngress, BillingRouteContext, BillingService, NodeIntent,
    };
    use crate::services::role_service;
    use crate::test_utils::{connect_test_database, test_app_config};

    #[tokio::test]
    async fn billing_disabled_keeps_metering_dark_for_wallet_charges() {
        let Some(db) = connect_test_database("billing_disabled_no_charge").await else {
            return;
        };
        let owner_id = "owner-dark-billing";
        insert_wallet(&db, owner_id).await;
        let service = BillingService::new(db.clone(), std::sync::Arc::new(test_app_config()));
        let billing = ServiceBilling {
            managed_execution: None,
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            platform_pricing: None,
            platform_pricing_cleanup_metric_code: None,
            byok_pricing: None,
            platform_key_pricing: None,
            byok_pricing_cleanup_metric_code: None,
            platform_key_pricing_cleanup_metric_code: None,
            component_cleanup_metric_codes: Vec::new(),
            resale_billable: true,
            resale_metric: BillingMetric::Requests,
            lago_resale_metric_code: Some("resale_requests".to_string()),
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner_id.to_string(),
            "actor-1".to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::NyxidManagedMaster,
            BillingMetric::Requests,
            Some(&billing),
            true,
        );

        let metered = service.open(&ctx).await.expect("open metering");
        assert!(metered.is_enabled());
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_owner_id": owner_id })
            .await
            .expect("find usage row")
            .expect("row exists");

        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            row.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert!(row.wallet_id.is_none());
    }

    #[tokio::test]
    async fn billing_enabled_without_wallet_allows_uncharged_platform_metering() {
        let Some(db) = connect_test_database("billing_enabled_no_wallet_meter_only").await else {
            return;
        };
        let owner_id = "owner-no-wallet";
        let mut config = test_app_config();
        config.billing_enabled = true;
        let service = BillingService::new(db.clone(), std::sync::Arc::new(config));
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner_id.to_string(),
            "actor-1".to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            None::<&ServiceBilling>,
            false,
        );

        let metered = service.open(&ctx).await.expect("open metering");
        assert!(metered.is_enabled());

        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_owner_id": owner_id })
            .await
            .expect("find usage row")
            .expect("row exists");

        assert_eq!(row.layer, BillingLayer::Platform);
        assert_eq!(
            row.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert!(row.wallet_id.is_none());
    }

    #[tokio::test]
    async fn billing_enabled_with_lago_auto_provisions_missing_wallet() {
        let Some(db) = connect_test_database("billing_auto_provision_on_open").await else {
            return;
        };
        role_service::seed_system_roles(&db)
            .await
            .expect("seed roles");
        insert_platform_rate(&db, 1).await;
        let owner = crate::services::auth_service::register_user(
            &db,
            "wallet-auto@example.com",
            "password123",
            Some("Wallet Auto"),
            None,
            true,
        )
        .await
        .expect("create owner");
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.lago_plan_code = "starter".to_string();
        let lago = Arc::new(FakeLago::default());
        let service = BillingService::new_with_lago(db.clone(), Arc::new(config), lago.clone());
        let billable_billing = ServiceBilling {
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            ..Default::default()
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner.user_id.clone(),
            owner.user_id.clone(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            Some(&billable_billing),
            false,
        );

        let metered = service.open(&ctx).await.expect("open metering");
        assert!(metered.is_enabled());
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": &owner.user_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_owner_id": &owner.user_id })
            .await
            .expect("find usage row")
            .expect("row exists");

        assert_eq!(wallet.lago_customer_id, owner.user_id);
        assert_eq!(
            wallet.lago_subscription_id.as_deref(),
            Some(format!("{}:starter", owner.user_id).as_str())
        );
        assert_eq!(
            wallet.lago_wallet_id.as_deref(),
            Some(format!("{}:wallet", owner.user_id).as_str())
        );
        assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 1);
        assert_eq!(row.layer, BillingLayer::Platform);
        assert_eq!(row.wallet_id.as_deref(), Some(wallet.id.as_str()));
    }

    #[tokio::test]
    async fn idempotent_open_does_not_reserve_wallet_twice() {
        let Some(db) = connect_test_database("billing_idempotent_open_reservation").await else {
            return;
        };
        db.collection::<mongodb::bson::Document>(crate::models::usage_meter::COLLECTION_NAME)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! { "transaction_id": 1 })
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await
            .expect("create usage transaction index");
        let owner_id = "owner-idempotent-open";
        insert_wallet(&db, owner_id).await;
        insert_platform_rate(&db, 1).await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        let service = BillingService::new_with_lago(
            db.clone(),
            Arc::new(config),
            Arc::new(FakeLago::default()),
        );
        let billing = ServiceBilling {
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            ..Default::default()
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            "same-billing-request".to_string(),
            owner_id.to_string(),
            owner_id.to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            Some(&billing),
            false,
        );

        service.open(&ctx).await.expect("first open");
        service.open(&ctx).await.expect("idempotent open");

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let row_count = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .count_documents(doc! { "billing_request_id": "same-billing-request" })
            .await
            .expect("count usage rows");

        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(1)
        );
        assert_eq!(row_count, 1);
    }

    #[tokio::test]
    async fn released_meter_retry_requires_a_fresh_billing_request_id() {
        let Some(db) = connect_test_database("billing_released_open_conflict").await else {
            return;
        };
        db.collection::<mongodb::bson::Document>(crate::models::usage_meter::COLLECTION_NAME)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! { "transaction_id": 1 })
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await
            .expect("create usage transaction index");
        let owner_id = "owner-released-open";
        insert_wallet(&db, owner_id).await;
        insert_platform_rate(&db, 1).await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        let service = BillingService::new_with_lago(
            db.clone(),
            Arc::new(config),
            Arc::new(FakeLago::default()),
        );
        let billing = ServiceBilling {
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            ..Default::default()
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            "released-billing-request".to_string(),
            owner_id.to_string(),
            owner_id.to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            Some(&billing),
            false,
        );

        let metered = service.open(&ctx).await.expect("first open");
        service
            .fail(&metered, "downstream failed before forwarding")
            .await
            .expect("release failed request");
        let error = service
            .open(&ctx)
            .await
            .expect_err("released billing id must conflict");

        assert!(matches!(error, crate::errors::AppError::Conflict(_)));
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "released-billing-request" })
            .await
            .expect("find usage row")
            .expect("usage row exists");
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(row.status, crate::models::usage_meter::UsageStatus::Failed);
    }

    #[tokio::test]
    async fn service_without_platform_billable_opts_out_of_charging() {
        let Some(db) = connect_test_database("billing_platform_opt_in").await else {
            return;
        };
        role_service::seed_system_roles(&db)
            .await
            .expect("seed roles");
        insert_platform_rate(&db, 1).await;
        let owner = crate::services::auth_service::register_user(
            &db,
            "wallet-optout@example.com",
            &format!("test-{}", Uuid::new_v4()),
            Some("Wallet Opt Out"),
            None,
            true,
        )
        .await
        .expect("create owner");
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.lago_plan_code = "starter".to_string();
        let lago = Arc::new(FakeLago::default());
        let service = BillingService::new_with_lago(db.clone(), Arc::new(config), lago.clone());
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner.user_id.clone(),
            owner.user_id.clone(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            None::<&ServiceBilling>,
            false,
        );

        service.open(&ctx).await.expect("open metering");

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": &owner.user_id })
            .await
            .expect("query wallet");
        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_owner_id": &owner.user_id })
            .await
            .expect("find usage row")
            .expect("row exists");

        assert!(wallet.is_none(), "free services must not provision wallets");
        assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 0);
        assert_eq!(row.wallet_id, None, "free services must not hold credits");
    }

    #[tokio::test]
    async fn billing_rollout_flag_disabled_skips_charging() {
        let Some(db) = connect_test_database("billing_rollout_flag_gate").await else {
            return;
        };
        role_service::seed_system_roles(&db)
            .await
            .expect("seed roles");
        insert_platform_rate(&db, 1).await;
        let owner = crate::services::auth_service::register_user(
            &db,
            "wallet-rollout@example.com",
            &format!("test-{}", Uuid::new_v4()),
            Some("Wallet Rollout"),
            None,
            true,
        )
        .await
        .expect("create owner");
        // Simulate the production default: the rollout flag is off unless a
        // staff override targets the owner (test builds default it on).
        crate::services::feature_flag_service::set_platform_override(
            &db,
            crate::services::feature_flag_service::BILLING_FLAG_KEY,
            &crate::services::feature_flag_service::FlagTarget::Global,
            false,
            &owner.user_id,
        )
        .await
        .expect("disable billing flag globally");

        let mut config = test_app_config();
        config.billing_enabled = true;
        config.lago_plan_code = "starter".to_string();
        let lago = Arc::new(FakeLago::default());
        let service = BillingService::new_with_lago(db.clone(), Arc::new(config), lago.clone());
        let billable_billing = ServiceBilling {
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            ..Default::default()
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner.user_id.clone(),
            owner.user_id.clone(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            Some(&billable_billing),
            false,
        );

        service.open(&ctx).await.expect("open metering");

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": &owner.user_id })
            .await
            .expect("query wallet");
        assert!(
            wallet.is_none(),
            "owners outside the rollout must not be charged even on billable services"
        );
        assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn lane_prices_sync_retry_clear_and_fund_verified_ledger_entries() {
        use crate::models::downstream_service::{
            COLLECTION_NAME as CATALOG, DownstreamService, test_helpers::dummy_service,
        };
        use crate::models::service_billing::{LanePricing, PlatformUsage, PricingSyncStatus};
        use crate::services::billing::{ledger, pricing};
        let db = crate::test_utils::connect_transaction_test_database("lane_billing").await;
        let mut catalog = dummy_service();
        catalog.id = Uuid::new_v4().to_string();
        catalog.slug = "service-one".into();
        let lane = |metric| LanePricing {
            model_prices: Vec::new(),
            components: Vec::new(),
            operations: vec![],
            metric,
            credits_per_unit: "01.250000".into(),
            lago_metric_code: "untrusted".into(),
            sync_status: PricingSyncStatus::Synced,
            sync_error: Some("untrusted".into()),
        };
        let mut billing = ServiceBilling {
            platform_billable: false,
            byok_pricing: Some(lane(BillingMetric::Requests)),
            platform_key_pricing: Some(lane(BillingMetric::Tokens)),
            ..Default::default()
        };
        pricing::normalize_lane_pricing(&catalog.slug, None, &mut billing).unwrap();
        assert_eq!(
            billing.byok_pricing.as_ref().unwrap().credits_per_unit,
            "1.25"
        );
        assert_eq!(
            billing.byok_pricing.as_ref().unwrap().sync_status,
            PricingSyncStatus::Pending
        );
        assert_eq!(
            billing.byok_pricing.as_ref().unwrap().lago_metric_code,
            "platform_svc_service-one_byok"
        );
        catalog.billing = Some(billing);
        db.collection::<DownstreamService>(CATALOG)
            .insert_one(&catalog)
            .await
            .unwrap();
        let mut missing_config = test_app_config();
        missing_config.lago_api_url = None;
        missing_config.lago_api_key = None;
        let unconfigured = BillingService::new(db.clone(), Arc::new(missing_config));
        assert!(!unconfigured.sync_service_price(&catalog).await.unwrap());
        let unavailable = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! { "_id": &catalog.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            unavailable
                .billing
                .unwrap()
                .platform_key_pricing
                .unwrap()
                .sync_status,
            PricingSyncStatus::Failed
        );
        let lago = Arc::new(FakeLago::default());
        lago.fail_price_sync.store(true, Ordering::SeqCst);
        assert!(
            !pricing::sync_service_price(&db, lago.as_ref(), "standard", &catalog)
                .await
                .unwrap()
        );
        let failed = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id": &catalog.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            failed
                .billing
                .as_ref()
                .unwrap()
                .byok_pricing
                .as_ref()
                .unwrap()
                .sync_status,
            PricingSyncStatus::Failed
        );
        // Advance the fixture to the next pass after the uncertain plan lease expires.
        crate::services::billing::plan_writers_tests::expire_plan_lease(&db, "standard").await;
        lago.fail_price_sync.store(false, Ordering::SeqCst);
        defer_plan_repair(&db).await;
        assert_eq!(
            pricing::retry_pending_service_prices(&db, lago.as_ref(), "standard")
                .await
                .unwrap(),
            1
        );
        catalog = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id": &catalog.id})
            .await
            .unwrap()
            .unwrap();
        let owner_id = Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        insert_wallet(&db, &owner_id).await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let billing_service =
            BillingService::new_with_lago(db.clone(), Arc::new(config), lago.clone());
        for credential in [
            CredentialClass::UserOwned,
            CredentialClass::NyxidManagedMaster,
        ] {
            let ctx = BillingRouteContext::new(
                BillingIngress::Proxy,
                Uuid::new_v4().to_string(),
                owner_id.clone(),
                owner_id.clone(),
                None,
                None,
                Some(catalog.id.clone()),
                Some(catalog.slug.clone()),
                NodeIntent::Direct,
                "bearer".into(),
                credential,
                BillingMetric::Requests,
                catalog.billing.as_ref(),
                false,
            );
            let metered = billing_service.open(&ctx).await.unwrap();
            billing_service.mark_forwarded(&metered).await.unwrap();
            billing_service
                .settle(
                    &metered,
                    PlatformUsage::llm_completion(100, 2),
                    None,
                    Some("grok-test".into()),
                )
                .await
                .unwrap();
            let row = db
                .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
                .find_one(doc! {"billing_request_id": &ctx.billing_request_id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.lago_metric_code, ctx.platform_lago_metric_code);
            assert_eq!(row.credential_class, credential);
            assert!(row.released);
        }
        // Usage journal appends are intentionally asynchronous in the existing
        // settlement contract. Wait boundedly for their durable completion.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if db
                    .collection::<mongodb::bson::Document>(
                        crate::models::billing_ledger::COLLECTION_NAME,
                    )
                    .count_documents(doc! {})
                    .await
                    .unwrap()
                    >= 2
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("lane settlements journaled");
        let report =
            ledger::verify_chain(&db, &ledger::TEST_BILLING_LEDGER_HMAC_KEY, None, None, None)
                .await
                .unwrap();
        assert!(report.break_info.is_none());
        // Admission no longer migrates this directly inserted wallet fixture:
        // cutover owns openings, so this chain contains only the two settlements.
        assert_eq!(report.checked_count, 2);
        let stale_snapshot = catalog.clone();
        let mut cleared = ServiceBilling::default();
        pricing::normalize_lane_pricing(&catalog.slug, catalog.billing.as_ref(), &mut cleared)
            .unwrap();
        assert!(cleared.byok_pricing_cleanup_metric_code.is_some());
        assert!(cleared.platform_key_pricing_cleanup_metric_code.is_some());
        catalog.billing = Some(cleared);
        db.collection::<DownstreamService>(CATALOG)
            .replace_one(doc! {"_id": &catalog.id}, &catalog)
            .await
            .unwrap();
        defer_plan_repair(&db).await;
        assert_eq!(
            pricing::retry_pending_service_prices(&db, lago.as_ref(), "standard")
                .await
                .unwrap(),
            1
        );
        assert_eq!(lago.price_removals.load(Ordering::SeqCst), 2);
        let stored = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id": &catalog.id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            stored
                .billing
                .unwrap()
                .byok_pricing_cleanup_metric_code
                .is_none()
        );
        // A sync started before a clear may finish after cleanup. Its obsolete
        // snapshot must restore cleanup intent rather than activate a charge.
        assert!(
            !pricing::sync_service_price(&db, lago.as_ref(), "standard", &stale_snapshot)
                .await
                .unwrap()
        );
        defer_plan_repair(&db).await;
        assert_eq!(
            pricing::retry_pending_service_prices(&db, lago.as_ref(), "standard")
                .await
                .unwrap(),
            1
        );
        assert_eq!(lago.price_removals.load(Ordering::SeqCst), 4);
        // Removed lanes keep their rates for historical usage, but retired.
        let rates =
            db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME);
        let lane_codes = doc! { "lago_metric_code": { "$in": ["platform_svc_service-one_byok", "platform_svc_service-one_pk"] } };
        assert_eq!(rates.count_documents(lane_codes.clone()).await.unwrap(), 2);
        let mut live = lane_codes;
        live.insert("retired_at", mongodb::bson::Bson::Null);
        assert_eq!(rates.count_documents(live).await.unwrap(), 0);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn mixed_lane_allowances_fund_only_the_charged_metric() {
        use crate::models::billing_target::BillingTargetKind;
        use crate::models::downstream_service::{
            COLLECTION_NAME as CATALOG, DownstreamService, test_helpers::dummy_service,
        };
        use crate::models::service_billing::{LanePricing, PlatformUsage, PricingSyncStatus};
        use crate::models::usage_allowance::{AllowanceRecurrence, UsageAllowance};
        use crate::services::billing::{allowances, metric_resolution, pricing};
        let db =
            crate::test_utils::connect_transaction_test_database("review_mixed_lane_allowances")
                .await;
        let owner = Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        insert_wallet(&db, &owner).await;
        let mut catalog = dummy_service();
        catalog.id = Uuid::new_v4().to_string();
        catalog.slug = "service-one".into();
        let lane = |metric| LanePricing {
            model_prices: Vec::new(),
            components: Vec::new(),
            operations: vec![],
            metric,
            credits_per_unit: "0.01".into(),
            lago_metric_code: String::new(),
            sync_status: PricingSyncStatus::Pending,
            sync_error: None,
        };
        let mut prices = ServiceBilling {
            byok_pricing: Some(lane(BillingMetric::Requests)),
            platform_key_pricing: Some(lane(BillingMetric::Tokens)),
            platform_metric: Some(BillingMetric::Bytes),
            ..Default::default()
        };
        pricing::normalize_lane_pricing(&catalog.slug, None, &mut prices).unwrap();
        catalog.billing = Some(prices);
        db.collection::<DownstreamService>(CATALOG)
            .insert_one(&catalog)
            .await
            .unwrap();
        let lago = Arc::new(FakeLago::default());
        pricing::sync_service_price(&db, lago.as_ref(), "standard", &catalog)
            .await
            .unwrap();
        catalog = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id": &catalog.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            metric_resolution::effective_platform_metric(&catalog),
            BillingMetric::Requests
        );
        assert!(metric_resolution::allowance_metric(&catalog, Some(BillingMetric::Bytes)).is_err());
        for metric in [None, Some(BillingMetric::Tokens)] {
            let allowance = allowances::create_allowance(
                &db,
                allowances::CreateAllowanceInput {
                    service_ref: catalog.id.clone(),
                    metric,
                    quantity: 3,
                    recurrence: AllowanceRecurrence::Monthly,
                    target_kind: BillingTargetKind::AllUsers,
                    target_user_ids: vec![],
                    target_org_ids: Vec::new(),
                    target_group_ids: Vec::new(),
                    created_by: owner.clone(),
                },
            )
            .await
            .unwrap();
            assert_eq!(allowance.metric, metric.unwrap_or(BillingMetric::Requests));
            let updated = allowances::update_allowance(
                &db,
                &allowance.id,
                allowances::UpdateAllowanceInput {
                    service_ref: Some(catalog.id.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(updated.metric, allowance.metric);
        }
        let definitions: Vec<UsageAllowance> =
            allowances::list_allowances(&db, false).await.unwrap();
        assert_eq!(definitions.len(), 2);
        let mut config = test_app_config();
        config.billing_enabled = true;
        let billing = BillingService::new_with_lago(db.clone(), Arc::new(config), lago);
        // Price sync invalidates profiles. Supply the reconcile result before
        // this benefit-only estimate spills into wallet funding at settlement.
        super::taxes::seed_test_profiles(&db).await;
        for credential in [
            CredentialClass::UserOwned,
            CredentialClass::NyxidManagedMaster,
        ] {
            let ctx = BillingRouteContext::new(
                BillingIngress::Proxy,
                Uuid::new_v4().to_string(),
                owner.clone(),
                owner.clone(),
                None,
                None,
                Some(catalog.id.clone()),
                Some(catalog.slug.clone()),
                NodeIntent::Direct,
                "bearer".into(),
                credential,
                BillingMetric::Bytes,
                catalog.billing.as_ref(),
                false,
            );
            let expected = if credential == CredentialClass::UserOwned {
                BillingMetric::Requests
            } else {
                BillingMetric::Tokens
            };
            assert_eq!(ctx.platform_metric, expected);
            let metered = billing.open(&ctx).await.unwrap();
            billing.mark_forwarded(&metered).await.unwrap();
            billing
                .settle(
                    &metered,
                    PlatformUsage {
                        model_charges: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        images: 0,
                        voice_seconds: 0,
                        requests: 5,
                        bytes: 100,
                        tokens: 7,
                        token_breakdown: None,
                        audio_tokens: None,
                        image_tokens: None,
                        reported_model: None,
                    },
                    None,
                    None,
                )
                .await
                .unwrap();
            let row = db
                .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
                .find_one(doc! {"billing_request_id": &ctx.billing_request_id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.metric, expected);
            assert_eq!(
                row.funding
                    .as_ref()
                    .unwrap()
                    .allowance_consumptions
                    .iter()
                    .map(|a| a.quantity)
                    .sum::<i64>(),
                3
            );
            assert_eq!(
                row.quantity,
                Some(if expected == BillingMetric::Requests {
                    5
                } else {
                    7
                })
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn component_precision_funding_recovery_and_cleanup() {
        use crate::models::billing_target::BillingTargetKind;
        use crate::models::downstream_service::{
            COLLECTION_NAME as CATALOG, DownstreamService, test_helpers::dummy_service,
        };
        use crate::models::service_billing::{PlatformUsage, PricingSyncStatus};
        use crate::models::usage_allowance::AllowanceRecurrence;
        use crate::services::billing::{allowances, grants, ledger, meter, pricing};
        use futures::TryStreamExt;
        use mongodb::event::{EventHandler, command::CommandEvent};
        let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = reads.clone();
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "component_precision",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(e) = event
                    && let Ok(collection) = e.command.get_str(&e.command_name)
                    && matches!(
                        (e.command_name.as_str(), collection),
                        ("find", "billing_rate_cache" | "usage_allowances")
                            | ("aggregate", "users")
                    )
                {
                    observed.lock().unwrap().push(collection.to_owned());
                }
            }),
        )
        .await;
        ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let owner = Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        insert_wallet(&db, &owner).await;
        let mut catalog = dummy_service();
        catalog.id = Uuid::new_v4().to_string();
        catalog.slug = "service-one".into();
        // The admin DTO is the actual API input shape, including 12-digit prices.
        let request: crate::handlers::services::UpdateServiceRequest = serde_json::from_value(serde_json::json!({"billing": {
            "byok_pricing":{"metric":"input_tokens","credits_per_unit":"0.000000250001","components":[
                {"metric":"output_tokens","credits_per_unit":"0.000001500001"},
                {"metric":"cache_read_tokens","credits_per_unit":"0.000000250001"},
                {"metric":"images","credits_per_unit":"0.25"}
            ]}
        }})).unwrap();
        let mut prices = request.billing.unwrap().value;
        pricing::normalize_lane_pricing(&catalog.slug, None, &mut prices).unwrap();
        catalog.billing = Some(prices);
        db.collection::<DownstreamService>(CATALOG)
            .insert_one(&catalog)
            .await
            .unwrap();
        let lago = Arc::new(FakeLago::default());
        pricing::sync_service_price(&db, lago.as_ref(), "standard", &catalog)
            .await
            .unwrap();
        catalog = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id": &catalog.id})
            .await
            .unwrap()
            .unwrap();
        let lane = catalog
            .billing
            .as_ref()
            .unwrap()
            .byok_pricing
            .as_ref()
            .unwrap();
        assert_eq!(lane.sync_status, PricingSyncStatus::Synced);
        assert_eq!(lane.components.len(), 3);
        assert!(
            lago.prices
                .lock()
                .unwrap()
                .iter()
                .any(|price| price.credits_per_unit == "0.000000250001")
        );
        let rate = db
            .collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .find_one(doc! { "lago_metric_code": &lane.lago_metric_code })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rate.credits_per_unit_micros, 0);
        assert_eq!(rate.credits_per_unit_pico, Some(250001));
        allowances::create_allowance(
            &db,
            allowances::CreateAllowanceInput {
                service_ref: catalog.id.clone(),
                metric: Some(BillingMetric::InputTokens),
                quantity: 4_000_000,
                recurrence: AllowanceRecurrence::Monthly,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: vec![],
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                created_by: owner.clone(),
            },
        )
        .await
        .unwrap();
        grants::issue_grants(
            &db,
            grants::IssueCreditGrantInput {
                allow_org_transfer: false,
                amount: None,
                service_limits: Vec::new(),
                request_id: None,
                amount_credits: 1,
                target_kind: BillingTargetKind::SelectedUsers,
                target_user_ids: vec![owner.clone()],
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                all_services: true,
                service_refs: vec![],
                expires_at: None,
                reason: None,
                granted_by: owner.clone(),
            },
        )
        .await
        .unwrap();
        let mut config = test_app_config();
        config.billing_enabled = true;
        let billing = BillingService::new_with_lago(db.clone(), Arc::new(config), lago.clone());
        // Recovery runs after the regular sweep refreshes invalidated profiles.
        super::taxes::seed_test_profiles(&db).await;
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner.clone(),
            owner.clone(),
            None,
            None,
            Some(catalog.id.clone()),
            Some(catalog.slug.clone()),
            NodeIntent::Direct,
            "bearer".into(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            catalog.billing.as_ref(),
            false,
        )
        .with_request_body(Some(br#"{"n":3}"#));
        let mut failed_ctx = ctx.clone();
        failed_ctx.billing_request_id = Uuid::new_v4().to_string();
        reads.lock().unwrap().clear();
        let failed_meter = billing.open(&failed_ctx).await.unwrap();
        assert_eq!(
            *reads.lock().unwrap(),
            ["billing_rate_cache", "users", "usage_allowances"]
        );
        billing
            .fail(&failed_meter, "pre-dispatch failure")
            .await
            .unwrap();
        for (name, field) in [
            (
                crate::models::billing_wallet::COLLECTION_NAME,
                "reserved_credits",
            ),
            (
                crate::models::credit_grant::COLLECTION_NAME,
                "reserved_micros",
            ),
            (
                crate::models::usage_allowance_period::COLLECTION_NAME,
                "reserved_quantity",
            ),
        ] {
            assert_eq!(
                db.collection::<mongodb::bson::Document>(name)
                    .count_documents(doc! { field: { "$gt": 0 } })
                    .await
                    .unwrap(),
                0,
                "{name} holds leaked after failure"
            );
        }
        let metered = billing.open(&ctx).await.unwrap();
        // An open retry must retain exactly one reservation per component.
        billing.open(&ctx).await.unwrap();
        let collection =
            db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME);
        assert_eq!(
            collection
                .count_documents(doc! { "billing_request_id": &ctx.billing_request_id })
                .await
                .unwrap(),
            4
        );
        billing.mark_forwarded(&metered).await.unwrap();
        let usage = PlatformUsage {
            requests: 1,
            input_tokens: 4_000_000,
            output_tokens: 1_000_000,
            cache_read_tokens: 4_000_000,
            images: 0,
            ..Default::default()
        };
        // Simulate a crash immediately after the coordinator has stored all quantities.
        collection.update_one(doc! { "transaction_id": meter::transaction_id(&ctx.billing_request_id, BillingLayer::Platform, None) },
            doc! { "$set": { "pending_platform_usage": mongodb::bson::to_bson(&usage).unwrap() } }).await.unwrap();
        meter::recover_pending_resale_intents(&db).await.unwrap();
        billing.settle(&metered, usage, None, None).await.unwrap();
        let rows: Vec<UsageMeterRow> = collection
            .find(doc! {"billing_request_id": &ctx.billing_request_id})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert!(
            rows.iter()
                .all(|row| row.released && row.funding.as_ref().unwrap().settled)
        );
        assert_eq!(
            rows.iter()
                .map(|row| &row.transaction_id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            4
        );
        for (metric, gross) in [
            (BillingMetric::InputTokens, 1_000_004),
            (BillingMetric::OutputTokens, 1_500_001),
            (BillingMetric::CacheReadTokens, 1_000_004),
            (BillingMetric::Images, 0),
        ] {
            let row = rows.iter().find(|row| row.metric == metric).unwrap();
            let funding = row.funding.as_ref().unwrap();
            assert_eq!(
                funding.total_charge,
                Some(crate::models::credits::Credits::from_micros(gross))
            );
            assert_eq!(
                crate::models::credits::Credits::checked_sum([
                    funding.allowance_funded.unwrap_or_default(),
                    funding.grant_funded.unwrap_or_default(),
                    funding.wallet_funded.unwrap_or_default(),
                ])
                .unwrap(),
                crate::models::credits::Credits::from_micros(gross)
            );
            if metric == BillingMetric::InputTokens {
                assert_eq!(funding.allowance_funded_quantity, Some(4_000_000));
            } else {
                assert_eq!(funding.allowance_funded_quantity, Some(0));
            }
            if metric == BillingMetric::Images {
                assert_eq!(funding.lago_billable_quantity_micros, Some(0));
                assert_eq!(
                    funding.wallet_charge_credits,
                    Some(crate::models::credits::Credits::from_whole(0))
                );
            }
        }
        assert_eq!(
            rows.iter()
                .map(|r| r.funding.as_ref().unwrap().grant_funded.unwrap_or_default())
                .try_fold(
                    crate::models::credits::Credits::ZERO,
                    crate::models::credits::Credits::checked_add
                )
                .unwrap(),
            crate::models::credits::Credits::from_whole(1)
        );
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! {"owner_id":&owner})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        // Issue #1672: component wallet remainders are no longer rounded up.
        assert_eq!(wallet.pending_lago_debits.to_string(), "1.500005");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if db
                    .collection::<mongodb::bson::Document>(
                        crate::models::billing_ledger::COLLECTION_NAME,
                    )
                    .count_documents(doc! {"movement":"usage_settled"})
                    .await
                    .unwrap()
                    == 2
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("component ledger entries durable");
        let entries: Vec<crate::models::billing_ledger::BillingLedgerEntry> = db
            .collection(crate::models::billing_ledger::COLLECTION_NAME)
            .find(doc! { "movement": "usage_settled" })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        for entry in entries {
            let row = rows
                .iter()
                .find(|row| row.id == entry.reference_id)
                .unwrap();
            assert_eq!(entry.metric, Some(row.metric));
            assert_eq!(
                entry.postings.first().map(|posting| posting.amount),
                row.funding.as_ref().unwrap().wallet_charge_credits
            );
        }
        let grant_entries: Vec<crate::models::billing_ledger::BillingLedgerEntry> = db
            .collection(crate::models::billing_ledger::COLLECTION_NAME)
            .find(doc! { "movement": "grant_consumed" })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(
            grant_entries
                .iter()
                .map(|entry| entry.postings[0].amount)
                .try_fold(
                    crate::models::credits::Credits::ZERO,
                    crate::models::credits::Credits::checked_add
                )
                .unwrap(),
            crate::models::credits::Credits::from_whole(1)
        );
        let report =
            ledger::verify_chain(&db, &ledger::TEST_BILLING_LEDGER_HMAC_KEY, None, None, None)
                .await
                .unwrap();
        assert!(report.break_info.is_none());
        let stale = catalog.clone();
        let mut cleared = ServiceBilling::default();
        pricing::normalize_lane_pricing(&catalog.slug, catalog.billing.as_ref(), &mut cleared)
            .unwrap();
        assert_eq!(cleared.component_cleanup_metric_codes.len(), 3);
        catalog.billing = Some(cleared);
        db.collection::<DownstreamService>(CATALOG)
            .replace_one(doc! {"_id":&catalog.id}, &catalog)
            .await
            .unwrap();
        pricing::retry_pending_service_prices(&db, lago.as_ref(), "standard")
            .await
            .unwrap();
        pricing::sync_service_price(&db, lago.as_ref(), "standard", &stale)
            .await
            .unwrap();
        pricing::retry_pending_service_prices(&db, lago.as_ref(), "standard")
            .await
            .unwrap();
        // The primary and three component rates stay priceable, but retired.
        let rates =
            db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME);
        assert_eq!(rates.count_documents(doc! {}).await.unwrap(), 4);
        assert_eq!(
            rates
                .count_documents(doc! { "retired_at": mongodb::bson::Bson::Null })
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn removed_prices_retire_rates_until_the_same_code_syncs_again() {
        use crate::models::downstream_service::{
            COLLECTION_NAME as CATALOG, DownstreamService, test_helpers::dummy_service,
        };
        use crate::models::service_billing::{
            LanePricing, PricingSyncStatus, ServicePlatformPricing,
        };
        use crate::services::billing::pricing;
        use futures::TryStreamExt;

        /// Save a legacy and a lane price (or clear both), reconcile, and
        /// return every cached rate.
        async fn reprice(
            db: &mongodb::Database,
            lago: &FakeLago,
            catalog: &mut DownstreamService,
            credits: Option<&str>,
        ) -> Vec<BillingRateCache> {
            let mut billing = ServiceBilling {
                platform_pricing: credits.map(|credits| ServicePlatformPricing {
                    credits_per_unit: credits.into(),
                    lago_metric_code: String::new(),
                    sync_status: PricingSyncStatus::Pending,
                    sync_error: None,
                }),
                byok_pricing: credits.map(|credits| LanePricing {
                    model_prices: Vec::new(),
                    components: Vec::new(),
                    operations: vec![],
                    metric: BillingMetric::Requests,
                    credits_per_unit: credits.into(),
                    lago_metric_code: String::new(),
                    sync_status: PricingSyncStatus::Pending,
                    sync_error: None,
                }),
                ..Default::default()
            };
            let current = catalog.billing.as_ref();
            pricing::normalize_platform_pricing(&catalog.slug, current, &mut billing).unwrap();
            pricing::normalize_lane_pricing(&catalog.slug, current, &mut billing).unwrap();
            catalog.billing = Some(billing);
            db.collection::<DownstreamService>(CATALOG)
                .replace_one(doc! { "_id": &catalog.id }, &*catalog)
                .upsert(true)
                .await
                .unwrap();
            defer_plan_repair(db).await;
            assert_eq!(
                pricing::retry_pending_service_prices(db, lago, "standard")
                    .await
                    .unwrap(),
                1
            );
            db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
                .find(doc! {})
                .sort(doc! { "_id": 1 })
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap()
        }

        let Some(db) = connect_test_database("billing_price_retire_resync").await else {
            return;
        };
        let lago = FakeLago::default();
        let mut catalog = dummy_service();
        catalog.id = Uuid::new_v4().to_string();
        catalog.slug = "service-one".into();
        let codes = ["platform_svc_service-one", "platform_svc_service-one_byok"];
        let summary = |rates: &[BillingRateCache]| {
            rates
                .iter()
                .map(|rate| {
                    (
                        rate.lago_metric_code.clone(),
                        rate.credits_per_unit_micros,
                        rate.retired_at.is_some(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let expect = |micros: i64, retired: bool| {
            codes
                .iter()
                .map(|code| (code.to_string(), micros, retired))
                .collect::<Vec<_>>()
        };

        let live = reprice(&db, &lago, &mut catalog, Some("0.5")).await;
        assert_eq!(summary(&live), expect(500_000, false));
        let retired = reprice(&db, &lago, &mut catalog, None).await;
        assert_eq!(summary(&retired), expect(500_000, true));
        assert_eq!(lago.price_removals.load(Ordering::SeqCst), 2);
        // Re-authoring reuses the stable codes; the full-row sync un-retires.
        let resynced = reprice(&db, &lago, &mut catalog, Some("0.75")).await;
        assert_eq!(summary(&resynced), expect(750_000, false));
        db.drop().await.unwrap();
    }

    async fn insert_platform_rate(db: &mongodb::Database, credits: i64) {
        db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .insert_one(BillingRateCache {
                id: BillingRateCache::cache_id("platform_requests", None),
                lago_metric_code: "platform_requests".to_string(),
                model: None,
                credits_per_unit_micros: credits * 1_000_000,
                credits_per_unit_pico: None,
                synced_at: Utc::now(),
                retired_at: None,
            })
            .await
            .expect("insert platform rate");
    }

    // These lifecycle fixtures exercise the service writer. Keep the independent
    // plan audit in its ordinary per-code backoff; the service retry remains due.
    async fn defer_plan_repair(db: &mongodb::Database) {
        db.collection::<mongodb::bson::Document>(crate::models::billing_plan_sync::CHARGE_COLLECTION)
            .update_many(doc! {"plan_code":"standard"}, doc! {"$set":{"repair_next_at":mongodb::bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(1))}})
            .await.unwrap();
    }

    #[derive(Default)]
    struct FakeLago {
        charges: std::sync::Mutex<std::collections::BTreeMap<(String, String), String>>,
        prices: std::sync::Mutex<Vec<crate::services::billing::lago_client::ServicePriceSync>>,
        wallet_creates: AtomicUsize,
        fail_price_sync: std::sync::atomic::AtomicBool,
        price_syncs: AtomicUsize,
        price_removals: AtomicUsize,
    }

    #[async_trait]
    impl crate::services::billing::lago_client::LagoApi for FakeLago {
        async fn tax_config(
            &self,
            _: &str,
            _: &str,
        ) -> crate::errors::AppResult<crate::services::billing::lago_client::LagoTaxConfig>
        {
            Ok(crate::services::billing::taxes::zero_config())
        }
        async fn sync_standard_charge(
            &self,
            _plan: &str,
            _input: &crate::services::billing::lago_client::ServicePriceSync,
        ) -> AppResult<()> {
            if self.fail_price_sync.load(Ordering::SeqCst) {
                return Err(crate::errors::AppError::BillingProviderUnavailable(
                    "test unavailable".into(),
                ));
            }
            self.charges.lock().unwrap().insert(
                (_plan.into(), _input.metric_code.clone()),
                _input.credits_per_unit.clone(),
            );
            self.prices.lock().unwrap().push(_input.clone());
            self.price_syncs.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn remove_standard_charge(&self, _plan: &str, _metric: &str) -> AppResult<()> {
            self.charges
                .lock()
                .unwrap()
                .remove(&(_plan.into(), _metric.into()));
            self.price_removals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn plan_charges(&self, plan: &str) -> AppResult<Vec<serde_json::Value>> {
            Ok(self.charges.lock().unwrap().iter().filter(|((p, _), _)| p == plan).map(|((_, code), amount)| serde_json::json!({
            "billable_metric_code": code, "charge_model":"standard", "properties":{"amount":amount}
        })).collect())
        }
        async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
            Ok(owner.external_customer_id.clone())
        }

        async fn ensure_subscription(
            &self,
            customer_id: &str,
            plan_code: &str,
        ) -> AppResult<String> {
            Ok(format!("{customer_id}:{plan_code}"))
        }

        async fn ensure_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
            self.wallet_creates.fetch_add(1, Ordering::SeqCst);
            Ok(LagoWallet {
                id: format!("{customer_id}:wallet"),
                balance_credits: crate::models::credits::Credits::from_whole(100),
            })
        }

        async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
            Ok(LagoAck {
                transaction_id: event.transaction_id.clone(),
            })
        }

        async fn record_events_batch(
            &self,
            events: &[LagoEvent],
        ) -> Result<Vec<LagoAck>, LagoError> {
            Ok(events
                .iter()
                .map(|event| LagoAck {
                    transaction_id: event.transaction_id.clone(),
                })
                .collect())
        }

        async fn current_usage(
            &self,
            customer_id: &str,
            subscription_id: &str,
        ) -> AppResult<LagoUsage> {
            crate::services::billing::lago_client::require_subscription_id(subscription_id)?;
            Ok(LagoUsage {
                customer_id: customer_id.to_string(),
                subscription_id: subscription_id.to_string(),
                raw: serde_json::json!({}),
            })
        }

        async fn wallet_balance(&self, _customer_id: &str) -> AppResult<i64> {
            Ok(100)
        }

        async fn entitlements(&self, _subscription_id: &str) -> AppResult<Vec<Entitlement>> {
            Ok(vec![Entitlement {
                code: "service-one".to_string(),
                raw: serde_json::json!({}),
            }])
        }
    }

    #[tokio::test]
    async fn existing_wallet_lookup_stays_behind_the_exact_cutover_fence() {
        let Some(db) = connect_test_database("billing_wallet_cutover_fence").await else {
            return;
        };
        // A pending cutover: no completed exact-v2 marker yet.
        db.collection::<mongodb::bson::Document>("billing_migrations")
            .delete_many(doc! {})
            .await
            .expect("clear markers");
        insert_wallet(&db, "owner-fenced").await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        let service = BillingService::new_with_lago(
            db.clone(),
            Arc::new(config),
            Arc::new(FakeLago::default()),
        );
        let error = service
            .ensure_wallet("owner-fenced")
            .await
            .expect_err("pending cutover must refuse wallet access");
        assert!(
            matches!(
                error,
                crate::errors::AppError::BillingProviderUnavailable(_)
            ),
            "{error:?}"
        );
        db.collection::<mongodb::bson::Document>("billing_migrations")
            .insert_one(doc! { "_id": "exact-v2", "completed_at": mongodb::bson::DateTime::now() })
            .await
            .expect("complete cutover");
        let existing = service.ensure_wallet("owner-fenced").await.expect("ready");
        assert!(!existing.created);
        assert_eq!(existing.wallet.id, "wallet-owner-fenced");
    }

    #[tokio::test]
    async fn new_wallets_receive_the_global_overdraft_cap_then_the_env_default() {
        let Some(db) = connect_test_database("billing_global_overdraft_cap").await else {
            return;
        };
        role_service::seed_system_roles(&db)
            .await
            .expect("seed roles");
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.billing_default_overdraft_cap_credits = 5;
        let lago = Arc::new(FakeLago::default());
        let service = BillingService::new_with_lago(db.clone(), Arc::new(config), lago.clone());
        let actor = crate::services::audit_service::AuditActor::from_auth_user(
            &crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()),
        );
        super::config::update_global_defaults(
            &db,
            &super::config::GlobalBillingPatch {
                default_overdraft_cap_credits: Some(Some(37)),
            },
            &actor,
            b"test-key",
        )
        .await
        .expect("set global cap");
        let first = crate::services::auth_service::register_user(
            &db,
            "cap-global@example.com",
            &uuid::Uuid::new_v4().to_string(),
            Some("Cap Global"),
            None,
            true,
        )
        .await
        .expect("create owner");
        let provisioned = service
            .ensure_wallet(&first.user_id)
            .await
            .expect("provision");
        assert!(provisioned.created);
        assert_eq!(
            provisioned.wallet.overdraft_cap_credits,
            crate::models::credits::Credits::from_whole(37)
        );
        assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 1);

        // Clearing the global value falls back to BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS.
        super::config::update_global_defaults(
            &db,
            &super::config::GlobalBillingPatch {
                default_overdraft_cap_credits: Some(None),
            },
            &actor,
            b"test-key",
        )
        .await
        .expect("clear global cap");
        let second = crate::services::auth_service::register_user(
            &db,
            "cap-env@example.com",
            &uuid::Uuid::new_v4().to_string(),
            Some("Cap Env"),
            None,
            true,
        )
        .await
        .expect("create owner");
        let provisioned = service
            .ensure_wallet(&second.user_id)
            .await
            .expect("provision");
        assert_eq!(
            provisioned.wallet.overdraft_cap_credits,
            crate::models::credits::Credits::from_whole(5)
        );
    }

    async fn insert_wallet(db: &mongodb::Database, owner_id: &str) {
        let now = Utc::now();
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(BillingWallet {
                snapshot_generation: 0,
                tax_generation: 0,
                stripe_enrollment: None,
                tax_guard_token: None,
                id: format!("wallet-{owner_id}"),
                owner_id: owner_id.to_string(),
                lago_customer_id: owner_id.to_string(),
                lago_wallet_id: Some(format!("{owner_id}:wallet")),
                lago_subscription_id: Some(format!("{owner_id}:plan")),
                plan_kind: PlanKind::Prepaid,
                balance_credits: crate::models::credits::Credits::from_whole(100),
                reserved_credits: crate::models::credits::Credits::from_whole(0),
                pending_lago_debits: crate::models::credits::Credits::from_whole(0),
                pending_topup_expiry_credits: crate::models::credits::Credits::from_whole(0),
                pending_transfer_out_credits: crate::models::credits::Credits::ZERO,
                active_wallet_transfer: None,
                has_payment_instrument: false,
                overdraft_cap_credits: crate::models::credits::Credits::from_whole(0),
                suspended: false,
                collection_state: CollectionState::Good,
                topup_expiry_checked_at: None,
                active_topup_expiry: None,
                balance_synced_at: now,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert wallet");
        crate::services::billing::taxes::seed_test_profiles(db).await;
    }
}

pub mod lago_carry;

pub mod exact_migration;

pub mod account_reconciliation;

#[cfg(test)]
mod exact_tests;
#[cfg(test)]
pub(crate) use exact_tests::{workspace_reserve, workspace_tariff, workspace_wallet};

#[cfg(test)]
mod legacy_v1_fixture;
#[cfg(test)]
mod operation_pricing_tests;

pub mod voice;

pub mod service_limits;
mod submissions;
pub mod summaries;

#[cfg(test)]
mod allocation_policy_tests;

#[cfg(test)]
mod plan_writers_tests;

/// Snapshot only identifiers exposed by the owner's thread history.
pub(crate) fn turn_usage_identity(
    row: &crate::models::assistant_conversation::AssistantConversation,
) -> Option<Box<crate::models::usage_meter::TurnUsageIdentity>> {
    let turn = row.active_turn.as_ref()?;
    if super::channel_guest_access::is_hosted_conversation(&row.id)
        || row.meta_grant.is_some()
        || row.guest_model_setup
        || row.group_id.is_some()
        || row.collaboration.is_some()
        || row.platform_thread.is_some()
        || turn.channel_guest.is_some()
        || row
            .channel
            .as_ref()
            .is_some_and(|channel| channel.org_execution.is_some())
    {
        return None;
    }
    let model_label = match row.model.as_str() {
        "nyxagent/chat" => Some("Default model".into()),
        model if super::assistant_nyxagent::valid_legacy_model(model) => {
            model.strip_prefix("nyxagent/").map(str::to_owned)
        }
        model if super::assistant_platform_model::valid_id(model) => Some(model.into()),
        _ => None,
    };
    Some(Box::new(crate::models::usage_meter::TurnUsageIdentity {
        conversation_id: row
            .voice_parent_conversation_id
            .as_ref()
            .unwrap_or(&row.id)
            .clone(),
        turn_id: turn.turn_id.clone(),
        agent_id: row.agent_id.clone(),
        run_id: turn
            .automation_work
            .as_ref()
            .map(|work| work.run_id.clone())
            .or_else(|| turn.trigger_run_id.clone()),
        model_label,
    }))
}

pub mod work_export;

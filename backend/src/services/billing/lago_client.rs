mod admission;
mod country_assignment;
use crate::models::credits::Credits;
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::errors::{AppError, AppResult};

#[path = "lago_current_usage.rs"]
pub(super) mod current_usage;

pub(crate) fn require_subscription_id(subscription_id: &str) -> AppResult<()> {
    if subscription_id.trim().is_empty() {
        return Err(AppError::BillingProviderUnavailable(
            "Current usage requires a subscription id".into(),
        ));
    }
    Ok(())
}

pub(super) const HTTP_TIMEOUT_SECS: u64 = 20;
// Bound sender scheduling delay well below either dispatch quiet period.
const DISPATCH_SEND_WINDOW_SECS: u64 = 30;
/// Lago attaches invoices to wallet transactions asynchronously; the payment
/// URL endpoint 422s until then. ~2.4s of retries covers a busy worker while
/// keeping the interactive checkout call responsive.
const PAYMENT_URL_MAX_ATTEMPTS: u32 = 5;
const PAYMENT_URL_RETRY_DELAY_MS: u64 = 600;
/// Invoice attachment + finalization for a wallet transaction usually
/// completes within a couple of seconds; ~6s of polling covers a busy
/// worker while keeping the interactive top-up call responsive.
const INVOICE_FINALIZE_MAX_ATTEMPTS: u32 = 10;
const INVOICE_FINALIZE_RETRY_DELAY_MS: u64 = 600;
const WALLET_TRANSACTION_PAGE_SIZE: usize = 100;
const MAX_WALLET_TRANSACTION_PAGES: u32 = 100;

/// Sender age starts when the durable dispatch marker commit returns.
#[derive(Clone, Debug)]
pub struct DispatchWindow {
    monotonic: Instant,
    wall: SystemTime,
}

impl DispatchWindow {
    pub fn capture() -> Self {
        Self {
            monotonic: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn ensure_fresh(&self) -> Result<(), LagoError> {
        let limit = Duration::from_secs(DISPATCH_SEND_WINDOW_SECS);
        if self.monotonic.elapsed() > limit
            || self.wall.elapsed().map_or(true, |elapsed| elapsed > limit)
        {
            return Err(LagoError::retry(
                "Dispatch send window elapsed; awaiting readback",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn aged_for_test(&self, monotonic: Duration, wall: Duration) -> Self {
        Self {
            monotonic: self.monotonic - monotonic,
            wall: self.wall - wall,
        }
    }
}

#[cfg(test)]
#[path = "dispatch_test_support.rs"]
pub(super) mod dispatch_test_support;

/// Outcome of a non-idempotent provider dispatch, before any readback.
#[derive(Debug)]
pub enum ProviderDispatch<T> {
    Applied(T),
    AlreadyExists(AppError),
    Refused(AppError),
    Ambiguous(AppError),
}
impl<T> ProviderDispatch<T> {
    fn from_legacy(result: AppResult<T>) -> Self {
        match result {
            Ok(value) => Self::Applied(value),
            Err(error) => Self::Ambiguous(error),
        }
    }
}

/// Full-state buyer-only update. Nulls are retained intentionally: Rails
/// strong scalar parameters permit nil and Lago v1.50 assigns present keys.
#[derive(Clone)]
pub struct LagoCustomerProfileSync {
    pub name: String,
    pub customer_type: crate::models::billing_profile::BillingCustomerType,
    pub legal_name: Option<String>,
    pub legal_number: Option<String>,
    pub tax_identification_number: Option<String>,
    pub address: Option<crate::models::billing_profile::BillingAddress>,
}
impl LagoCustomerProfileSync {
    pub fn payload(&self, external_id: &str) -> Value {
        let a = self.address.as_ref();
        json!({"customer":{"external_id":external_id,"name":self.name,"customer_type":self.customer_type,
            "legal_name":self.legal_name,"legal_number":self.legal_number,"tax_identification_number":self.tax_identification_number,
            "address_line1":a.and_then(|a|a.line1.as_deref()),"address_line2":a.and_then(|a|a.line2.as_deref()),
            "city":a.and_then(|a|a.city.as_deref()),"state":a.and_then(|a|a.state.as_deref()),
            "zipcode":a.and_then(|a|a.postal_code.as_deref()),"country":a.map(|a|a.country.as_str())}})
    }
}
fn profile_tax_codes(customer: &Value) -> AppResult<std::collections::BTreeSet<String>> {
    customer["taxes"]
        .as_array()
        .ok_or_else(|| {
            AppError::BillingProviderUnavailable("Lago customer taxes unavailable".into())
        })?
        .iter()
        .map(|t| {
            t["code"].as_str().map(str::to_owned).ok_or_else(|| {
                AppError::BillingProviderUnavailable("Lago customer tax code unavailable".into())
            })
        })
        .collect()
}

/// Metadata-only outcome: sync never changes tax assignments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LagoProfileSyncOutcome {
    Synced,
    HeldEuAutoTax,
    HeldPostWriteTaxDrift,
}

/// Profile ordering certainty, before generic provider errors lose the phase.
/// A completed full-state write may be retried; only a potentially late write
/// must retain the quiet claim. No provider payload or error text is retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSyncError {
    DefiniteNoWrite,
    Uncertain,
}
impl ProfileSyncError {
    pub(super) fn transport(mutating: bool, error: &reqwest::Error) -> Self {
        if !mutating || error.is_connect() {
            Self::DefiniteNoWrite
        } else {
            Self::Uncertain
        }
    }
    pub(super) fn response(mutating: bool, status: StatusCode) -> Self {
        if !mutating || status.is_client_error() {
            Self::DefiniteNoWrite
        } else {
            Self::Uncertain
        }
    }
}

/// Both values must come from the same active wallet in one list response.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WalletPair {
    pub wallet_id: String,
    #[serde(with = "crate::models::credits::whole")]
    pub settled: Credits,
    #[serde(with = "crate::models::credits::whole")]
    pub consumed: Credits,
}

#[derive(Clone)]
pub struct WalletReading {
    pub balance: Credits,
    pub pair: Option<WalletPair>,
    /// The selected balance explicitly names a different wallet or customer.
    pub binding_mismatch: bool,
}

impl From<Credits> for WalletReading {
    fn from(balance: Credits) -> Self {
        Self {
            balance,
            pair: None,
            binding_mismatch: false,
        }
    }
}

#[async_trait]
#[allow(
    clippy::double_must_use,
    reason = "async_trait adds must_use to its generated boxed futures"
)]
pub trait LagoApi: Send + Sync {
    async fn country_tax_capability(
        &self,
        _policy: &super::country_tax::CountryTaxPolicy,
    ) -> Result<bool, super::country_tax::TaxAssignmentError> {
        Ok(false)
    }
    async fn country_tax_definition(&self, _code: &str) -> AppResult<Option<Value>> {
        Ok(None)
    }
    async fn country_tax_receipt(
        &self,
        _operation_id: &str,
        _customer_external_id: &str,
        _policy: &super::country_tax::CountryTaxPolicy,
    ) -> Result<
        Option<crate::models::billing_country_tax_state::CountryTaxReceipt>,
        super::country_tax::TaxAssignmentError,
    > {
        Err(super::country_tax::TaxAssignmentError::Unsupported)
    }
    async fn assign_country_tax(
        &self,
        _request: &crate::models::billing_country_tax_state::CountryTaxOperation,
        _policy: &super::country_tax::CountryTaxPolicy,
    ) -> Result<
        crate::models::billing_country_tax_state::CountryTaxReceipt,
        super::country_tax::TaxAssignmentError,
    > {
        Err(super::country_tax::TaxAssignmentError::Unsupported)
    }

    fn credit_period_config(&self) -> Option<&external_purchases::CreditPeriodConfig> {
        None
    }

    async fn record_external_credit_refund(
        &self,
        _wallet: &crate::models::billing_wallet::BillingWallet,
        _purchase_id: &str,
        _refund: &external_purchases::ExternalReversal<'_>,
        _secret: &str,
    ) -> AppResult<String> {
        Err(external_purchases::unavailable())
    }

    async fn verify_external_credit_wallet(
        &self,
        _wallet: &crate::models::billing_wallet::BillingWallet,
        _account_id: &str,
        _secret: &str,
    ) -> AppResult<()> {
        Err(external_purchases::unavailable())
    }

    async fn record_external_credit_purchase(
        &self,
        _wallet: &crate::models::billing_wallet::BillingWallet,
        _payment: &external_purchases::ExternalPayment,
        _secret: &str,
    ) -> AppResult<external_purchases::ExternalPurchaseReceipt> {
        Err(external_purchases::unavailable())
    }

    async fn wallet_transfer_eligible(&self, _wallet_id: &str) -> AppResult<bool> {
        Ok(false)
    }
    async fn expire_wallet_lots(
        &self,
        _input: &WalletExpiryInput,
    ) -> AppResult<WalletExpiryReceipt> {
        Err(AppError::CreditTransferUnsupported(
            "Targeted purchased-credit expiry requires atomic provider support".into(),
        ))
    }
    async fn wallet_expiration_receipt(
        &self,
        _operation_id: &str,
    ) -> AppResult<Option<WalletExpiryReceipt>> {
        Ok(None)
    }
    fn supports_wallet_transfers(&self) -> bool {
        false
    }
    async fn create_wallet_transfer(
        &self,
        _input: &WalletTransferInput,
    ) -> AppResult<WalletTransferReceipt> {
        Err(AppError::CreditTransferUnsupported(
            "A compatible atomic provider is required".into(),
        ))
    }
    async fn wallet_transfer_receipt(
        &self,
        _operation_id: &str,
    ) -> AppResult<Option<WalletTransferReceipt>> {
        Err(AppError::CreditTransferUnsupported(
            "A compatible atomic provider is required".into(),
        ))
    }
    async fn tax_config(
        &self,
        _customer_id: &str,
        _subscription_id: &str,
    ) -> AppResult<LagoTaxConfig> {
        Err(AppError::BillingProviderUnavailable(
            "Lago tax configuration is unavailable".into(),
        ))
    }
    async fn tax_config_in_batch(
        &self,
        customer_id: &str,
        subscription_id: &str,
        _batch: &mut TaxBatch,
    ) -> AppResult<LagoTaxConfig> {
        self.tax_config(customer_id, subscription_id).await
    }
    /// Returns a distinct tax-guard outcome; never writes tax assignments.
    async fn sync_customer_profile(
        &self,
        _external_id: &str,
        _input: &LagoCustomerProfileSync,
    ) -> Result<LagoProfileSyncOutcome, ProfileSyncError> {
        Err(ProfileSyncError::DefiniteNoWrite)
    }
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String>;
    async fn ensure_subscription(&self, customer_id: &str, plan_code: &str) -> AppResult<String>;
    /// Readback only; the caller owns dispatch and quiet-period retry authority.
    async fn find_wallet(&self, _customer_id: &str) -> AppResult<Option<LagoWallet>> {
        Ok(None)
    }
    /// Dispatch after the caller has durably recorded the creation attempt.
    async fn create_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
        self.ensure_wallet(customer_id).await
    }
    async fn dispatch_wallet_create(
        &self,
        customer_id: &str,
        window: &DispatchWindow,
    ) -> ProviderDispatch<LagoWallet> {
        if let Err(error) = window.ensure_fresh() {
            return classify_dispatch(error);
        }
        ProviderDispatch::from_legacy(self.create_wallet(customer_id).await)
    }
    async fn ensure_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
        Ok(LagoWallet {
            id: customer_id.to_string(),
            balance_credits: Credits::ZERO,
        })
    }

    async fn create_wallet_topup(
        &self,
        wallet_id: &str,
        _request: &WalletTopUpInput,
    ) -> AppResult<WalletTopUpCheckout> {
        Err(AppError::BillingProviderUnavailable(format!(
            "Lago wallet top-up is not supported for wallet '{wallet_id}'"
        )))
    }

    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError>;
    async fn record_events_batch(&self, events: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError>;
    async fn current_usage(&self, customer_id: &str, subscription_id: &str)
    -> AppResult<LagoUsage>;
    /// Background observation has a bounded response and a typed provider wait.
    async fn current_usage_for_comparison(
        &self,
        customer_id: &str,
        subscription_id: &str,
    ) -> AppResult<LagoUsage> {
        self.current_usage(customer_id, subscription_id).await
    }

    /// Compatibility method for old adapters. Exact production reads override the method below.
    async fn wallet_balance(&self, customer_id: &str) -> AppResult<i64>;
    async fn wallet_balance_exact(&self, customer_id: &str) -> AppResult<Credits> {
        self.wallet_balance_credits(customer_id).await
    }
    async fn wallet_reading(
        &self,
        customer_id: &str,
        _wallet_id: Option<&str>,
    ) -> AppResult<WalletReading> {
        self.wallet_balance_exact(customer_id).await.map(Into::into)
    }
    async fn wallet_balance_credits(&self, customer_id: &str) -> AppResult<Credits> {
        self.wallet_balance(customer_id)
            .await
            .map(Credits::from_whole)
    }
    async fn admission_entitlements(
        &self,
        _owner: &str,
        subscription_id: &str,
    ) -> AppResult<Vec<Entitlement>> {
        self.entitlements(subscription_id).await
    }
    async fn entitlements(&self, subscription_id: &str) -> AppResult<Vec<Entitlement>>;
    /// Strict live subscription identity for paid Machine admission. Older
    /// adapters must opt in; feature entitlements alone are not billing proof.
    async fn runtime_subscription(&self, _subscription_id: &str) -> AppResult<RuntimeSubscription> {
        Err(AppError::BillingProviderUnavailable(
            "Lago runtime subscription verification is not supported".into(),
        ))
    }
    /// Effective subscription charges and metric definitions for finite Sandbox
    /// windows. A plan-cache read cannot prove customized subscription prices.
    async fn sandbox_subscription(
        &self,
        _subscription_id: &str,
        _metric_codes: &[String],
    ) -> AppResult<SandboxProviderSnapshot> {
        Err(AppError::BillingProviderUnavailable(
            "Lago Sandbox subscription verification is not supported".into(),
        ))
    }
    async fn verify_sandbox_wallet(&self, _customer_id: &str, _wallet_id: &str) -> AppResult<()> {
        Err(AppError::BillingProviderUnavailable(
            "Lago Sandbox wallet verification is not supported".into(),
        ))
    }
    /// Per-unit rates for the plan's standard charges, used to refresh the
    /// local rate cache. Defaults to empty so fakes opt in explicitly.
    async fn plan_rates(&self, _plan_code: &str) -> AppResult<PlanRates> {
        Ok(PlanRates::default())
    }
    async fn subscription_invoices(
        &self,
        _customer_id: &str,
        _page: u32,
        _per_page: u32,
    ) -> AppResult<Value> {
        Err(AppError::BillingProviderUnavailable(
            "Lago subscription invoices are unavailable".into(),
        ))
    }
    /// Credit (top-up) invoices for a customer, used to resolve payment
    /// outcomes for the top-up history. Defaults to empty for fakes.
    async fn credit_invoices(&self, _external_customer_id: &str) -> AppResult<Vec<InvoiceSummary>> {
        Ok(Vec::new())
    }
    async fn invoice_detail(&self, _lago_invoice_id: &str) -> AppResult<Option<Value>> {
        Err(AppError::BillingProviderUnavailable(
            "Lago invoice detail unavailable".into(),
        ))
    }
    /// A single invoice, or None when it does not exist.
    async fn invoice_summary(&self, _lago_invoice_id: &str) -> AppResult<Option<InvoiceSummary>> {
        Ok(None)
    }
    /// The downloadable PDF URL for an invoice; None while Lago is still
    /// generating the document.
    async fn invoice_download_url(&self, _lago_invoice_id: &str) -> AppResult<Option<String>> {
        Ok(None)
    }
    /// (wallet_transaction_id, invoice_id) pairs for a wallet, used to
    /// backfill invoice links on top-up sessions stored before the id was
    /// captured at creation. Defaults to empty for fakes.
    async fn wallet_transaction_invoices(
        &self,
        _wallet_id: &str,
    ) -> AppResult<Vec<(String, String)>> {
        Ok(Vec::new())
    }
    /// Settled wallet transactions used for per-purchase expiry accounting.
    async fn wallet_transactions(&self, _wallet_id: &str) -> AppResult<Vec<LagoWalletTransaction>> {
        Ok(Vec::new())
    }
    /// Remove credits from a wallet. Lago traceable wallets consume inbound
    /// transactions in priority/FIFO order, matching NyxID's expiry sweep.
    async fn void_wallet_credits(
        &self,
        wallet_id: &str,
        _amount: Credits,
        _operation_id: &str,
    ) -> AppResult<String> {
        Err(AppError::BillingProviderUnavailable(format!(
            "Lago wallet credit voiding is not supported for wallet '{wallet_id}'"
        )))
    }
    async fn dispatch_wallet_void(
        &self,
        wallet_id: &str,
        amount: Credits,
        operation_id: &str,
        window: &DispatchWindow,
    ) -> ProviderDispatch<String> {
        if let Err(error) = window.ensure_fresh() {
            return classify_dispatch(error);
        }
        ProviderDispatch::from_legacy(
            self.void_wallet_credits(wallet_id, amount, operation_id)
                .await,
        )
    }
    /// Complete charges, including flags and per-charge filters, for plan repair.
    async fn plan_charges(&self, _plan_code: &str) -> AppResult<Vec<Value>> {
        Err(AppError::BillingProviderUnavailable(
            "Lago plan readback is not supported".into(),
        ))
    }
    /// Create or update a NyxID-owned sum metric and its standard charge on
    /// the configured plan. Fakes opt out unless a pricing test needs it.
    async fn sync_standard_charge(
        &self,
        _plan_code: &str,
        _input: &ServicePriceSync,
    ) -> AppResult<()> {
        Err(AppError::BillingProviderUnavailable(
            "Lago service-price synchronization is not supported".to_string(),
        ))
    }
    /// Remove a NyxID-owned standard charge while preserving every other
    /// charge on the plan. Fakes opt out unless a pricing test needs it.
    async fn remove_standard_charge(&self, plan_code: &str, _metric_code: &str) -> AppResult<()> {
        Err(AppError::BillingProviderUnavailable(format!(
            "Lago service-price removal is not supported for plan '{plan_code}'"
        )))
    }
}

/// Owned by a single sequential sweep on one provider. Never shared with
/// admission, webhooks, another plan epoch or the next sweep.
#[derive(Default)]
pub struct TaxBatch {
    epoch: Option<i64>,
    max_age: chrono::Duration,
    entities: std::collections::HashMap<String, (chrono::DateTime<chrono::Utc>, Value)>,
    pub(super) entity_read_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl TaxBatch {
    pub(super) fn prepare(&mut self, epoch: i64, ttl: u64) {
        self.entity_read_at = None;
        if self.epoch.replace(epoch) != Some(epoch) {
            self.entities.clear();
        }
        self.max_age = chrono::Duration::seconds((ttl / 3).min(20) as i64);
        let cutoff = chrono::Utc::now() - self.max_age;
        self.entities.retain(|_, (at, _)| *at > cutoff);
    }
}

#[derive(Clone, Debug)]
pub struct LagoTaxConfig {
    pub customer: Value,
    pub plan: Value,
    pub billing_entity: Value,
}

/// A trimmed Lago invoice used for top-up history and receipt downloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvoiceSummary {
    pub lago_id: String,
    pub number: String,
    pub total_amount_cents: i64,
    /// Lago lifecycle status: draft, finalized, voided, ...
    pub status: String,
    /// Payment outcome: pending, succeeded, failed.
    pub payment_status: String,
    pub external_customer_id: Option<String>,
    pub issuing_date: Option<String>,
}

/// Provider-owned identity and lifecycle of the subscription that will receive
/// runtime events. No customer profile, payment data or credentials are exposed.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RuntimeSubscription {
    pub external_id: String,
    pub external_customer_id: String,
    pub plan_code: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxProviderSnapshot {
    pub subscription: RuntimeSubscription,
    pub rates: Vec<PlanRate>,
}

pub(crate) mod external_purchases;
mod sandbox;
mod sandbox_wallet;

/// A per-unit price from a Lago plan charge, converted to micro-credits
/// (1 credit = 1 USD, matching the wallet rate_amount NyxID provisions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRate {
    pub lago_metric_code: String,
    pub credits_per_unit_micros: i64,
    pub credits_per_unit_pico: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanRates {
    pub rates: Vec<PlanRate>,
    pub rejected: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServicePriceSync {
    pub metric_code: String,
    pub metric_name: String,
    pub metric_description: String,
    pub credits_per_unit: String,
}

#[derive(Clone)]
pub struct LagoClient {
    admissions: std::sync::Arc<admission::Admissions>,
    wallet_transfer_v1: bool,
    base_url: String,
    api_key: String,
    payment_provider_code: Option<String>,
    credit_period_config: Option<external_purchases::CreditPeriodConfig>,
    http: reqwest::Client,
}

fn plan_update_with_standard_charge(
    response: &Value,
    metric_id: &str,
    input: &ServicePriceSync,
) -> AppResult<Value> {
    let mut plan = lago_plan_for_update(response)?;
    let existing = plan
        .remove("charges")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut charges = Vec::with_capacity(existing.len().saturating_add(1));
    let mut replaced = false;
    for charge in existing {
        let matches = charge_matches_metric(&charge, Some(metric_id), &input.metric_code);
        let mut charge = existing_charge_for_plan_update(charge)?;
        if matches {
            let object = charge.as_object_mut().ok_or_else(|| {
                AppError::BillingProviderUnavailable(
                    "Lago plan returned a non-object charge".to_string(),
                )
            })?;
            object.insert(
                "billable_metric_id".to_string(),
                Value::String(metric_id.to_string()),
            );
            object.insert(
                "charge_model".to_string(),
                Value::String("standard".to_string()),
            );
            object.insert("invoiceable".to_string(), Value::Bool(true));
            object.insert("pay_in_advance".to_string(), Value::Bool(false));
            object.insert("prorated".to_string(), Value::Bool(false));
            object.insert("filters".to_string(), json!([]));
            object.insert("group_properties".to_string(), json!([]));
            object.insert("min_amount_cents".to_string(), json!(0));
            object.insert(
                "properties".to_string(),
                json!({ "amount": input.credits_per_unit }),
            );
            replaced = true;
        }
        charges.push(charge);
    }
    if !replaced {
        charges.push(json!({
            "billable_metric_id": metric_id,
            "charge_model": "standard",
            "invoiceable": true,
            "pay_in_advance": false,
            "prorated": false,
            "filters": [],
            "group_properties": [],
            "min_amount_cents": 0,
            "properties": { "amount": input.credits_per_unit },
        }));
    }
    plan.insert("charges".to_string(), Value::Array(charges));
    Ok(json!({ "plan": plan }))
}

fn plan_update_without_metric_charge(
    response: &Value,
    metric_code: &str,
) -> AppResult<Option<Value>> {
    let mut plan = lago_plan_for_update(response)?;
    let existing = plan
        .remove("charges")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut removed = false;
    let mut charges = Vec::with_capacity(existing.len());
    for charge in existing {
        if charge_matches_metric(&charge, None, metric_code) {
            removed = true;
        } else {
            charges.push(existing_charge_for_plan_update(charge)?);
        }
    }
    if !removed {
        return Ok(None);
    }
    plan.insert("charges".to_string(), Value::Array(charges));
    Ok(Some(json!({ "plan": plan })))
}

fn lago_plan_for_update(response: &Value) -> AppResult<serde_json::Map<String, Value>> {
    let response_plan = response
        .get("plan")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            AppError::BillingProviderUnavailable(
                "Lago plan response did not include a plan object".to_string(),
            )
        })?;
    for required in [
        "name",
        "code",
        "interval",
        "amount_cents",
        "amount_currency",
    ] {
        if !response_plan.contains_key(required) {
            return Err(AppError::BillingProviderUnavailable(format!(
                "Lago plan response did not include required field '{required}'"
            )));
        }
    }
    // GET /plans/{code} also returns response-only fields and nested resources
    // such as fixed_charges. Sending those back is unsafe: their response ids
    // use `lago_id`, while the update API expects `id`, so Lago can recreate
    // them. Round-trip only the accepted plan scalars; charges are handled
    // separately because PUT replaces that complete array.
    let mut plan = serde_json::Map::new();
    for field in [
        "name",
        "invoice_display_name",
        "code",
        "interval",
        "description",
        "amount_cents",
        "amount_currency",
        "trial_period",
        "pay_in_advance",
        "bill_charges_monthly",
        "bill_fixed_charges_monthly",
    ] {
        if let Some(value) = response_plan.get(field) {
            plan.insert(field.to_string(), value.clone());
        }
    }
    if let Some(charges) = response_plan.get("charges") {
        plan.insert("charges".to_string(), charges.clone());
    }
    Ok(plan)
}

fn existing_charge_for_plan_update(mut charge: Value) -> AppResult<Value> {
    let object = charge.as_object_mut().ok_or_else(|| {
        AppError::BillingProviderUnavailable("Lago plan returned a non-object charge".to_string())
    })?;
    for field in [
        "taxes",
        "tax_codes",
        "applied_taxes",
        "taxes_rate",
        "taxes_amount_cents",
        "taxes_precise_amount_cents",
    ] {
        object.remove(field);
    }
    if object.get("id").is_none_or(|value| value.is_null()) {
        let id = object
            .get("lago_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::BillingProviderUnavailable(
                    "Lago existing plan charge did not include an id".to_string(),
                )
            })?
            .to_string();
        object.insert("id".to_string(), Value::String(id));
    }
    Ok(charge)
}

fn charge_matches_metric(charge: &Value, metric_id: Option<&str>, metric_code: &str) -> bool {
    metric_id.is_some_and(|id| value_string(charge, &["billable_metric_id"]).as_deref() == Some(id))
        || value_string(charge, &["billable_metric_code"]).as_deref() == Some(metric_code)
        || charge
            .get("billable_metric")
            .and_then(|metric| value_string(metric, &["code"]))
            .as_deref()
            == Some(metric_code)
}

/// Compare the published economics, not serializer shape. Lago 1.50 emits
/// default booleans, but missing defaults and presentation metadata are harmless.
pub(super) fn standard_charge_matches(
    charges: &[Value],
    code: &str,
    desired: Option<&ServicePriceSync>,
) -> bool {
    let matches: Vec<_> = charges
        .iter()
        .filter(|c| charge_matches_metric(c, None, code))
        .collect();
    let Some(desired) = desired else {
        return matches.is_empty();
    };
    if matches.len() != 1 {
        return false;
    }
    let charge = matches[0];
    let price = desired
        .credits_per_unit
        .parse::<crate::models::credits::Credits>()
        .ok()
        .map(|value| value.pico());
    let properties = &charge["properties"];
    charge.get("charge_model").and_then(Value::as_str) == Some("standard")
        && default_flag_matches(charge.get("invoiceable"), true)
        && default_flag_matches(charge.get("pay_in_advance"), false)
        && default_flag_matches(charge.get("prorated"), false)
        && price.is_some()
        && properties.get("amount").and_then(decimal_value) == price
        && ["filters", "group_properties"].iter().all(|field| empty_property(charge.get(field)))
        && ["pricing_group_keys", "grouped_by", "group_properties"].iter()
            .all(|field| empty_property(properties.get(field)))
        && charge.get("min_amount_cents").is_none_or(|v| v.is_null() || decimal_value(v).is_some_and(|n| n <= 0))
        // A custom currency conversion changes the price independently of amount.
        && charge.get("applied_pricing_unit").is_none_or(|v| v.is_null()
            || v.get("conversion_rate").and_then(decimal_value) == Some(1_000_000_000_000))
}

fn default_flag_matches(value: Option<&Value>, expected: bool) -> bool {
    value.is_none_or(|v| v.is_null() || v.as_bool() == Some(expected))
}

fn empty_property(value: Option<&Value>) -> bool {
    value.is_none_or(|v| {
        v.is_null()
            || v.as_array().is_some_and(Vec::is_empty)
            || v.as_object().is_some_and(serde_json::Map::is_empty)
    })
}

fn decimal_value(value: &Value) -> Option<i128> {
    let raw = match value {
        Value::String(value) => std::borrow::Cow::Borrowed(value.as_str()),
        Value::Number(value) => std::borrow::Cow::Owned(value.to_string()),
        _ => return None,
    };
    raw.parse::<crate::models::credits::Credits>()
        .ok()
        .map(|value| value.pico())
}

impl LagoClient {
    pub fn new(base_url: String, api_key: String) -> AppResult<Self> {
        let base_url = base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(AppError::BillingNotConfigured(
                "LAGO_API_URL is empty".to_string(),
            ));
        }
        if api_key.trim().is_empty() {
            return Err(AppError::BillingNotConfigured(
                "LAGO_API_KEY is empty".to_string(),
            ));
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
            .build()
            .map_err(|err| {
                AppError::Internal(format!("failed to build Lago HTTP client: {err}"))
            })?;

        Ok(Self {
            admissions: Default::default(),
            wallet_transfer_v1: false,
            base_url,
            api_key,
            payment_provider_code: None,
            credit_period_config: None,
            http,
        })
    }

    /// Link newly created customers to this Lago payment provider connection
    /// (a "stripe" connection code) so top-up checkout URLs can be generated.
    pub fn with_payment_provider_code(mut self, code: Option<String>) -> Self {
        self.payment_provider_code = code;
        self
    }

    pub(crate) fn with_credit_period_config(
        mut self,
        config: Option<external_purchases::CreditPeriodConfig>,
    ) -> Self {
        self.credit_period_config = config;
        self
    }

    pub fn with_wallet_transfers(mut self, enabled: bool) -> Self {
        self.wallet_transfer_v1 = enabled;
        self
    }

    fn url(&self, path: &str) -> String {
        let path = path.trim_start_matches('/');
        if self.base_url.ends_with("/api/v1") {
            format!("{}/{}", self.base_url, path)
        } else {
            format!("{}/api/v1/{}", self.base_url, path)
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, self.url(path))
            .bearer_auth(&self.api_key)
            .header(reqwest::header::ACCEPT, "application/json")
    }

    async fn profile_request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, ProfileSyncError> {
        let mutating = method == reqwest::Method::POST;
        let mut request = self.request(method, path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ProfileSyncError::transport(mutating, &e))?;
        if !response.status().is_success() {
            return Err(ProfileSyncError::response(mutating, response.status()));
        }
        response.json().await.map_err(|_| {
            if mutating {
                ProfileSyncError::Uncertain
            } else {
                ProfileSyncError::DefiniteNoWrite
            }
        })
    }

    async fn json_request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, LagoError> {
        self.json_request_with_window(method, path, body, None)
            .await
    }

    async fn json_request_with_window(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        window: Option<&DispatchWindow>,
    ) -> Result<Value, LagoError> {
        let is_read = method == reqwest::Method::GET;
        let mut builder = self.request(method, path);
        if let Some(body) = body {
            builder = builder.json(&body);
        }

        // No await between the dual-clock check and handing the request to reqwest.
        if let Some(window) = window {
            window.ensure_fresh()?;
        }
        let response = builder.send().await.map_err(LagoError::from_reqwest)?;
        let status = response.status();
        let text = match response.text().await {
            Ok(text) => text,
            // An answer to a read that did not arrive whole says nothing. A write
            // was accepted by its status, so its caller decides what is missing.
            Err(error) if is_read && status.is_success() => {
                return Err(LagoError::from_reqwest(error));
            }
            Err(_) => String::new(),
        };
        let json = match parse_lago_json(&text) {
            Ok(json) => json,
            Err(_) if is_read && status.is_success() => {
                return Err(LagoError::retry("Lago answered a read without valid JSON"));
            }
            Err(_) => Value::Null,
        };

        if status.is_success() {
            Ok(json)
        } else {
            Err(LagoError::from_response(status, json, text))
        }
    }

    async fn get_one_by_external_id(
        &self,
        resource: &str,
        wrapper_key: &str,
        external_id: &str,
    ) -> AppResult<Option<Value>> {
        let path = format!("{}/{}", resource, urlencoding::encode(external_id));
        match self.json_request(reqwest::Method::GET, &path, None).await {
            Ok(value) => Ok(value.get(wrapper_key).cloned().or(Some(value))),
            Err(error) if error.status == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(lago_error_to_app(error)),
        }
    }
}

#[async_trait]
impl LagoApi for LagoClient {
    async fn country_tax_capability(
        &self,
        policy: &super::country_tax::CountryTaxPolicy,
    ) -> Result<bool, super::country_tax::TaxAssignmentError> {
        self.assignment_capability(policy).await
    }
    async fn country_tax_definition(&self, code: &str) -> AppResult<Option<Value>> {
        self.get_one_by_external_id("taxes", "tax", code).await
    }
    async fn country_tax_receipt(
        &self,
        operation_id: &str,
        customer_external_id: &str,
        policy: &super::country_tax::CountryTaxPolicy,
    ) -> Result<
        Option<crate::models::billing_country_tax_state::CountryTaxReceipt>,
        super::country_tax::TaxAssignmentError,
    > {
        self.assignment_receipt(operation_id, customer_external_id, policy)
            .await
    }
    async fn assign_country_tax(
        &self,
        input: &crate::models::billing_country_tax_state::CountryTaxOperation,
        policy: &super::country_tax::CountryTaxPolicy,
    ) -> Result<
        crate::models::billing_country_tax_state::CountryTaxReceipt,
        super::country_tax::TaxAssignmentError,
    > {
        self.assignment_apply(input, policy).await
    }

    fn credit_period_config(&self) -> Option<&external_purchases::CreditPeriodConfig> {
        self.credit_period_config.as_ref()
    }

    async fn record_external_credit_refund(
        &self,
        wallet: &crate::models::billing_wallet::BillingWallet,
        purchase_id: &str,
        refund: &external_purchases::ExternalReversal<'_>,
        secret: &str,
    ) -> AppResult<String> {
        self.post_external_credit_refund(wallet, purchase_id, refund, secret)
            .await
    }

    async fn verify_external_credit_wallet(
        &self,
        wallet: &crate::models::billing_wallet::BillingWallet,
        account_id: &str,
        secret: &str,
    ) -> AppResult<()> {
        self.read_external_credit_capability(wallet, account_id, secret)
            .await
    }

    async fn record_external_credit_purchase(
        &self,
        wallet: &crate::models::billing_wallet::BillingWallet,
        payment: &external_purchases::ExternalPayment,
        secret: &str,
    ) -> AppResult<external_purchases::ExternalPurchaseReceipt> {
        self.post_external_credit_purchase(wallet, payment, secret)
            .await
    }

    async fn wallet_transfer_eligible(&self, wallet_id: &str) -> AppResult<bool> {
        if !self.wallet_transfer_v1 {
            return Ok(false);
        }
        let path = format!(
            "wallet_transfer_capabilities/{}",
            urlencoding::encode(wallet_id)
        );
        match self.json_request(reqwest::Method::GET, &path, None).await {
            Ok(value) => {
                let cap = &value["wallet_transfer_capability"];
                Ok(cap["wallet_id"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(wallet_id))
                    && cap["version"].as_str() == Some("v1")
                    && cap["eligible"].as_bool() == Some(true)
                    && cap["targeted_expiry"].as_bool() == Some(true))
            }
            Err(error)
                if matches!(
                    error.status,
                    Some(
                        StatusCode::NOT_FOUND
                            | StatusCode::METHOD_NOT_ALLOWED
                            | StatusCode::NOT_IMPLEMENTED
                    )
                ) =>
            {
                Ok(false)
            }
            Err(_) => Err(AppError::BillingProviderUnavailable(
                "Provider wallet transfer capability is unavailable".into(),
            )),
        }
    }
    async fn expire_wallet_lots(
        &self,
        input: &WalletExpiryInput,
    ) -> AppResult<WalletExpiryReceipt> {
        if !self.wallet_transfer_v1 {
            return Err(AppError::CreditTransferUnsupported(
                "Targeted purchased-credit expiry requires atomic provider support".into(),
            ));
        }
        match self
            .json_request(
                reqwest::Method::POST,
                "wallet_expirations",
                Some(json!({"wallet_expiration":input})),
            )
            .await
        {
            Ok(payload) => parse_wallet_expiry_receipt(payload),
            Err(error) => Err(expiry_error(error)),
        }
    }
    async fn wallet_expiration_receipt(
        &self,
        operation_id: &str,
    ) -> AppResult<Option<WalletExpiryReceipt>> {
        if !self.wallet_transfer_v1 {
            return Err(AppError::CreditTransferUnsupported(
                "Targeted purchased-credit expiry requires atomic provider support".into(),
            ));
        }
        let path = format!("wallet_expirations/{}", urlencoding::encode(operation_id));
        match self.json_request(reqwest::Method::GET, &path, None).await {
            Ok(payload) => parse_wallet_expiry_receipt(payload).map(Some),
            Err(error) if error.status == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(expiry_error(error)),
        }
    }
    fn supports_wallet_transfers(&self) -> bool {
        self.wallet_transfer_v1
    }

    async fn create_wallet_transfer(
        &self,
        input: &WalletTransferInput,
    ) -> AppResult<WalletTransferReceipt> {
        if !self.wallet_transfer_v1 {
            return Err(AppError::CreditTransferUnsupported(
                "A compatible atomic provider is required".into(),
            ));
        }
        let response = self
            .json_request(
                reqwest::Method::POST,
                "wallet_transfers",
                Some(serde_json::json!({"wallet_transfer": input})),
            )
            .await;
        match response {
            Ok(payload) => parse_wallet_transfer_receipt(payload),
            Err(error) => match error.status {
                Some(StatusCode::UNPROCESSABLE_ENTITY)
                    if error.code.as_deref() == Some("immutable_operation_rejected") =>
                {
                    Err(AppError::ValidationError(
                        "Provider rejected transfer eligibility".into(),
                    ))
                }
                Some(
                    StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED,
                ) => Err(AppError::CreditTransferUnsupported(
                    "Provider does not support atomic wallet transfers".into(),
                )),
                Some(StatusCode::CONFLICT) => Err(AppError::Conflict(
                    "Provider transfer identity conflicts".into(),
                )),
                _ => Err(AppError::BillingProviderUnavailable(
                    "Provider transfer result is uncertain".into(),
                )),
            },
        }
    }

    async fn wallet_transfer_receipt(
        &self,
        operation_id: &str,
    ) -> AppResult<Option<WalletTransferReceipt>> {
        if !self.wallet_transfer_v1 {
            return Err(AppError::CreditTransferUnsupported(
                "A compatible atomic provider is required".into(),
            ));
        }
        let path = format!("wallet_transfers/{}", urlencoding::encode(operation_id));
        match self.json_request(reqwest::Method::GET, &path, None).await {
            Ok(payload) => parse_wallet_transfer_receipt(payload).map(Some),
            Err(error) if error.status == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(_) => Err(AppError::BillingProviderUnavailable(
                "Provider transfer receipt is unavailable".into(),
            )),
        }
    }

    async fn sync_customer_profile(
        &self,
        external_id: &str,
        input: &LagoCustomerProfileSync,
    ) -> Result<LagoProfileSyncOutcome, ProfileSyncError> {
        use ProfileSyncError::{DefiniteNoWrite, Uncertain};
        let value = self
            .profile_request(
                reqwest::Method::GET,
                &format!("customers/{}", urlencoding::encode(external_id)),
                None,
            )
            .await?;
        let customer = value.get("customer").unwrap_or(&value);
        if customer["external_id"].as_str() != Some(external_id) {
            return Err(DefiniteNoWrite);
        }
        let entity = customer["billing_entity_code"]
            .as_str()
            .ok_or(DefiniteNoWrite)?;
        let entity = self
            .profile_request(
                reqwest::Method::GET,
                &format!("billing_entities/{}", urlencoding::encode(entity)),
                None,
            )
            .await?;
        match entity
            .pointer("/billing_entity/eu_tax_management")
            .and_then(Value::as_bool)
        {
            Some(false) => {}
            Some(true) => return Ok(LagoProfileSyncOutcome::HeldEuAutoTax),
            None => return Err(DefiniteNoWrite),
        }
        let taxes = profile_tax_codes(customer).map_err(|_| DefiniteNoWrite)?;
        let response = self
            .profile_request(
                reqwest::Method::POST,
                "customers",
                Some(input.payload(external_id)),
            )
            .await?;
        let after = &response["customer"];
        if after["external_id"].as_str() != Some(external_id) {
            return Err(Uncertain);
        }
        Ok(
            if taxes == profile_tax_codes(after).map_err(|_| Uncertain)? {
                LagoProfileSyncOutcome::Synced
            } else {
                LagoProfileSyncOutcome::HeldPostWriteTaxDrift
            },
        )
    }

    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
        if let Some(existing) = self
            .get_one_by_external_id("customers", "customer", &owner.external_customer_id)
            .await?
            && value_string(&existing, &["external_id"])
                .as_deref()
                .is_some_and(|id| id == owner.external_customer_id)
        {
            return Ok(owner.external_customer_id.clone());
        }

        let mut customer = json!({
            "external_id": owner.external_customer_id,
            "name": owner.name,
            "email": owner.email,
        });
        if let Some(code) = &self.payment_provider_code {
            customer["billing_configuration"] = json!({
                "payment_provider": "stripe",
                "payment_provider_code": code,
                "sync_with_provider": true,
            });
        }
        let body = json!({ "customer": customer });
        match self
            .json_request(reqwest::Method::POST, "customers", Some(body))
            .await
        {
            Ok(_) => Ok(owner.external_customer_id.clone()),
            Err(error) => {
                match self
                    .get_one_by_external_id("customers", "customer", &owner.external_customer_id)
                    .await?
                {
                    Some(existing)
                        if value_string(&existing, &["external_id"]).as_deref()
                            == Some(owner.external_customer_id.as_str()) =>
                    {
                        Ok(owner.external_customer_id.clone())
                    }
                    _ => Err(lago_error_to_app(error)),
                }
            }
        }
    }

    async fn ensure_subscription(&self, customer_id: &str, plan_code: &str) -> AppResult<String> {
        let external_id = subscription_external_id(customer_id, plan_code);
        if let Some(existing) = self
            .get_one_by_external_id("subscriptions", "subscription", &external_id)
            .await?
            && value_string(&existing, &["external_id"])
                .as_deref()
                .is_some_and(|id| id == external_id)
        {
            return Ok(external_id);
        }

        let body = json!({
            "subscription": {
                "external_customer_id": customer_id,
                "external_id": external_id,
                "plan_code": plan_code,
                "billing_time": "calendar",
            }
        });
        match self
            .json_request(reqwest::Method::POST, "subscriptions", Some(body))
            .await
        {
            Ok(_) => Ok(subscription_external_id(customer_id, plan_code)),
            Err(error) => {
                match self
                    .get_one_by_external_id("subscriptions", "subscription", &external_id)
                    .await?
                {
                    Some(existing)
                        if value_string(&existing, &["external_id"]).as_deref()
                            == Some(external_id.as_str()) =>
                    {
                        Ok(external_id)
                    }
                    _ => Err(lago_error_to_app(error)),
                }
            }
        }
    }

    async fn find_wallet(&self, customer_id: &str) -> AppResult<Option<LagoWallet>> {
        self.get_wallet_by_customer_id(customer_id).await
    }

    async fn ensure_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
        if let Some(wallet) = self.get_wallet_by_customer_id(customer_id).await? {
            return Ok(wallet);
        }

        self.create_wallet(customer_id).await
    }

    async fn create_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
        match self
            .dispatch_wallet_create(customer_id, &DispatchWindow::capture())
            .await
        {
            ProviderDispatch::Applied(wallet) => Ok(wallet),
            ProviderDispatch::Refused(error) => Err(error),
            ProviderDispatch::AlreadyExists(error) | ProviderDispatch::Ambiguous(error) => {
                self.find_wallet(customer_id).await?.ok_or(error)
            }
        }
    }

    async fn dispatch_wallet_create(
        &self,
        customer_id: &str,
        window: &DispatchWindow,
    ) -> ProviderDispatch<LagoWallet> {
        let body = json!({
            "wallet": {
                "external_customer_id": customer_id,
                "currency": "USD",
                // Lago v1.50 has a unique active (customer_id, code) index.
                "code": "nyxid",
                // Lago requires a credit-to-currency rate on wallet creation;
                // NyxID credits are denominated 1:1 with the wallet currency.
                "rate_amount": "1",
            }
        });
        match self
            .json_request_with_window(reqwest::Method::POST, "wallets", Some(body), Some(window))
            .await
        {
            Ok(value) => match extract_wallet(&value) {
                Some(wallet) => ProviderDispatch::Applied(wallet),
                None => ProviderDispatch::Ambiguous(AppError::BillingProviderUnavailable(
                    "Lago wallet creation response did not include a wallet id".into(),
                )),
            },
            Err(error) => classify_dispatch(error),
        }
    }

    async fn create_wallet_topup(
        &self,
        wallet_id: &str,
        request: &WalletTopUpInput,
    ) -> AppResult<WalletTopUpCheckout> {
        let body = json!({
            "wallet_transaction": {
                "wallet_id": wallet_id,
                // Lago validates credit amounts as decimal strings and
                // rejects JSON numbers with invalid_paid_credits.
                "paid_credits": request.amount_credits.to_string(),
                // granted_credits are FREE/promotional in Lago and ADDITIVE to
                // paid_credits. A paid top-up must grant ONLY the purchased
                // amount, so this is 0; otherwise the customer receives 2N
                // credits for an N payment. See #1050.
                "granted_credits": "0",
                "external_id": request.external_id,
                "invoice_requires_successful_payment": true,
            }
        });
        let value = self
            .json_request(reqwest::Method::POST, "wallet_transactions", Some(body))
            .await
            .map_err(lago_error_to_app)?;

        let transaction = extract_wallet_topup_transaction(&value).ok_or_else(|| {
            AppError::BillingProviderUnavailable(
                "Lago top-up response did not include a wallet transaction id".to_string(),
            )
        })?;
        // The invoice must be finalized BEFORE the first payment URL
        // request. On Lago >= 1.50 an early request does not fail: it
        // permanently caches a Stripe session snapshotted from the $0
        // draft invoice, leaving an unpayable checkout.
        let lago_invoice_id = self
            .await_topup_invoice_finalized(wallet_id, &transaction)
            .await?;
        let payment_details = self
            .generate_wallet_transaction_payment_url(&transaction.wallet_transaction_id)
            .await?;

        Ok(WalletTopUpCheckout {
            wallet_transaction_id: transaction.wallet_transaction_id,
            lago_invoice_id: Some(lago_invoice_id),
            payment_url: payment_details.payment_url,
            payment_provider: Some(payment_details.payment_provider),
        })
    }

    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
        let body = json!({ "event": event });
        self.json_request(reqwest::Method::POST, "events", Some(body))
            .await
            .map(|_| LagoAck {
                transaction_id: event.transaction_id.clone(),
            })
    }

    async fn record_events_batch(&self, events: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        if events.is_empty() {
            return Ok(Vec::new());
        }
        let body = json!({ "events": events });
        match self
            .json_request(reqwest::Method::POST, "events/batch", Some(body))
            .await
        {
            Ok(_) => Ok(events
                .iter()
                .map(|event| LagoAck {
                    transaction_id: event.transaction_id.clone(),
                })
                .collect()),
            Err(error)
                if matches!(
                    error.status,
                    Some(StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED)
                ) =>
            {
                let mut acks = Vec::with_capacity(events.len());
                for event in events {
                    acks.push(self.record_event(event).await?);
                }
                Ok(acks)
            }
            Err(error) => Err(error),
        }
    }

    async fn current_usage(
        &self,
        customer_id: &str,
        subscription_id: &str,
    ) -> AppResult<LagoUsage> {
        crate::services::billing::lago_client::require_subscription_id(subscription_id)?;
        let path = format!(
            "customers/{}/current_usage?external_subscription_id={}",
            urlencoding::encode(customer_id),
            urlencoding::encode(subscription_id)
        );
        let value = self
            .json_request(reqwest::Method::GET, &path, None)
            .await
            .map_err(lago_error_to_app)?;
        Ok(LagoUsage {
            customer_id: customer_id.to_string(),
            subscription_id: subscription_id.to_string(),
            raw: value,
        })
    }

    async fn current_usage_for_comparison(
        &self,
        customer_id: &str,
        subscription_id: &str,
    ) -> AppResult<LagoUsage> {
        require_subscription_id(subscription_id)?;
        let path = format!(
            "customers/{}/current_usage?external_subscription_id={}",
            urlencoding::encode(customer_id),
            urlencoding::encode(subscription_id)
        );
        let mut response = self
            .request(reqwest::Method::GET, &path)
            .send()
            .await
            .map_err(|error| lago_error_to_app(LagoError::from_reqwest(error)))?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(AppError::RateLimited);
        }
        if response.status().is_client_error()
            && !matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            )
        {
            let reason = if matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE) {
                "subscription_unavailable"
            } else {
                "provider_request_rejected"
            };
            return Ok(LagoUsage {
                customer_id: customer_id.into(),
                subscription_id: subscription_id.into(),
                raw: json!({"usage_comparison_finding":reason}),
            });
        }
        if !response.status().is_success() {
            return Err(AppError::BillingProviderUnavailable(format!(
                "Current usage returned HTTP {}",
                response.status().as_u16()
            )));
        }
        const LIMIT: usize = 1024 * 1024;
        let mut bytes = Vec::new();
        let mut oversized = response.content_length().is_some_and(|n| n > LIMIT as u64);
        while !oversized {
            let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| lago_error_to_app(LagoError::from_reqwest(error)))?
            else {
                break;
            };
            if chunk.len() > LIMIT.saturating_sub(bytes.len()) {
                oversized = true;
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        let raw = if oversized {
            json!({"usage_comparison_finding":"response_too_large"})
        } else {
            std::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| parse_lago_json(s).ok())
                .unwrap_or(Value::Null)
        };
        Ok(LagoUsage {
            customer_id: customer_id.into(),
            subscription_id: subscription_id.into(),
            raw,
        })
    }

    async fn wallet_balance(&self, customer_id: &str) -> AppResult<i64> {
        Ok(self
            .wallet_balance_exact(customer_id)
            .await?
            .display_whole())
    }

    async fn wallet_balance_exact(&self, customer_id: &str) -> AppResult<Credits> {
        Ok(self.wallet_reading(customer_id, None).await?.balance)
    }

    async fn wallet_reading(
        &self,
        customer_id: &str,
        wallet_id: Option<&str>,
    ) -> AppResult<WalletReading> {
        let value = self
            .json_request(
                reqwest::Method::GET,
                &format!(
                    "wallets?external_customer_id={}",
                    urlencoding::encode(customer_id)
                ),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        parse_wallet_reading(&value, customer_id, wallet_id)
            .or_else(|| {
                let balance = extract_active_wallet_balance_credits(&value)?;
                let wallet = find_wallet_object(active_wallet_value(&value).unwrap_or(&value))?;
                let differs = |keys: &[&str], bound: &str| {
                    !bound.trim().is_empty()
                        && value_string(wallet, keys)
                            .is_some_and(|id| !id.trim().is_empty() && id != bound)
                };
                let binding_mismatch = differs(&["external_customer_id"], customer_id)
                    || wallet_id.is_some_and(|id| {
                        differs(&["lago_id", "id", "wallet_id", "lago_wallet_id"], id)
                    });
                Some(WalletReading {
                    balance,
                    pair: None,
                    binding_mismatch,
                })
            })
            .ok_or_else(|| {
                AppError::BillingProviderUnavailable(
                    "Lago wallet balance response did not include a balance".to_string(),
                )
            })
    }

    async fn entitlements(&self, subscription_id: &str) -> AppResult<Vec<Entitlement>> {
        let path = format!(
            "subscriptions/{}/entitlements",
            urlencoding::encode(subscription_id)
        );
        let value = self
            .json_request(reqwest::Method::GET, &path, None)
            .await
            .map_err(lago_error_to_app)?;
        Ok(parse_entitlements(&value))
    }

    async fn admission_entitlements(
        &self,
        owner: &str,
        subscription_id: &str,
    ) -> AppResult<Vec<Entitlement>> {
        // Queueing, the provider GET and reading its body share the caller's
        // original HTTP budget. Dropping this future also releases its place
        // or the flight lock without publishing a partial answer.
        tokio::time::timeout(
            Duration::from_secs(HTTP_TIMEOUT_SECS),
            self.admission_read(owner, subscription_id),
        )
        .await
        .map_err(|_| {
            AppError::BillingProviderUnavailable("Lago entitlement lookup timed out".into())
        })?
    }

    async fn runtime_subscription(&self, subscription_id: &str) -> AppResult<RuntimeSubscription> {
        if subscription_id.is_empty() || subscription_id != subscription_id.trim() {
            return Err(AppError::BillingProviderUnavailable(
                "Lago runtime subscription identity is invalid".into(),
            ));
        }
        let value = self
            .get_one_by_external_id("subscriptions", "subscription", subscription_id)
            .await?
            .ok_or_else(|| {
                AppError::BillingProviderUnavailable(
                    "Lago runtime subscription was not found".into(),
                )
            })?;
        let subscription: RuntimeSubscription = serde_json::from_value(value).map_err(|_| {
            AppError::BillingProviderUnavailable(
                "Lago runtime subscription proof is incomplete".into(),
            )
        })?;
        if subscription.external_id != subscription_id
            || [
                subscription.external_customer_id.as_str(),
                subscription.plan_code.as_str(),
                subscription.status.as_str(),
            ]
            .iter()
            .any(|value| value.is_empty() || *value != value.trim())
        {
            return Err(AppError::BillingProviderUnavailable(
                "Lago runtime subscription proof does not match".into(),
            ));
        }
        Ok(subscription)
    }

    async fn sandbox_subscription(
        &self,
        subscription_id: &str,
        metric_codes: &[String],
    ) -> AppResult<SandboxProviderSnapshot> {
        self.sandbox_subscription_impl(subscription_id, metric_codes)
            .await
    }

    async fn verify_sandbox_wallet(&self, customer_id: &str, wallet_id: &str) -> AppResult<()> {
        self.verify_sandbox_wallet_impl(customer_id, wallet_id)
            .await
    }

    async fn wallet_transaction_invoices(
        &self,
        wallet_id: &str,
    ) -> AppResult<Vec<(String, String)>> {
        let value = self
            .json_request(
                reqwest::Method::GET,
                &format!(
                    "wallets/{}/wallet_transactions?per_page=100",
                    urlencoding::encode(wallet_id)
                ),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        Ok(value
            .get("wallet_transactions")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some((
                            value_string(item, &["lago_id"])?,
                            value_string(item, &["lago_invoice_id"])?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn wallet_transactions(&self, wallet_id: &str) -> AppResult<Vec<LagoWalletTransaction>> {
        let mut transactions = Vec::new();
        for page in 1..=MAX_WALLET_TRANSACTION_PAGES {
            let value = self
                .json_request(
                    reqwest::Method::GET,
                    &format!(
                        "wallets/{}/wallet_transactions?per_page={WALLET_TRANSACTION_PAGE_SIZE}&page={page}",
                        urlencoding::encode(wallet_id)
                    ),
                    None,
                )
                .await
                .map_err(lago_error_to_app)?;
            let items = value
                .get("wallet_transactions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let item_count = items.len();
            for item in &items {
                transactions.push(wallet_transaction_from_value(item).ok_or_else(|| {
                    AppError::BillingProviderUnavailable(
                        "invalid Lago wallet transaction; expiry requires complete exact history"
                            .into(),
                    )
                })?);
            }
            if item_count < WALLET_TRANSACTION_PAGE_SIZE {
                break;
            }
            if page == MAX_WALLET_TRANSACTION_PAGES {
                tracing::warn!(
                    wallet_id,
                    max_pages = MAX_WALLET_TRANSACTION_PAGES,
                    page_size = WALLET_TRANSACTION_PAGE_SIZE,
                    "Lago wallet transaction history reached the safety cap; skipping expiry because \
                     FIFO history is incomplete"
                );
                return Err(AppError::BillingProviderUnavailable(format!(
                    "Lago wallet '{wallet_id}' transaction history exceeds the safe pagination limit"
                )));
            }
        }
        Ok(transactions)
    }

    async fn void_wallet_credits(
        &self,
        wallet_id: &str,
        amount: Credits,
        operation_id: &str,
    ) -> AppResult<String> {
        match self
            .dispatch_wallet_void(wallet_id, amount, operation_id, &DispatchWindow::capture())
            .await
        {
            ProviderDispatch::Applied(receipt) => Ok(receipt),
            ProviderDispatch::Refused(error)
            | ProviderDispatch::AlreadyExists(error)
            | ProviderDispatch::Ambiguous(error) => Err(error),
        }
    }

    async fn dispatch_wallet_void(
        &self,
        wallet_id: &str,
        amount: Credits,
        operation_id: &str,
        window: &DispatchWindow,
    ) -> ProviderDispatch<String> {
        if amount <= Credits::ZERO {
            return ProviderDispatch::Refused(AppError::ValidationError(
                "wallet void amount must be positive".into(),
            ));
        }
        // Lago wallet credits have five decimal places.
        let amount = match credits_to_lago_void_amount(amount) {
            Ok(amount) => amount,
            Err(error) => return ProviderDispatch::Refused(error),
        };
        let transaction_name = purchased_credit_expiry_transaction_name(operation_id);
        let value = match self
            .json_request_with_window(
                reqwest::Method::POST,
                "wallet_transactions",
                Some(json!({ "wallet_transaction": {
                    "wallet_id": wallet_id,
                    "voided_credits": amount,
                    "name": transaction_name,
                }})),
                Some(window),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return classify_dispatch(error),
        };
        match value
            .get("wallet_transactions")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| value_string(item, &["lago_id", "id"]))
        {
            Some(receipt) => ProviderDispatch::Applied(receipt),
            None => ProviderDispatch::Ambiguous(AppError::BillingProviderUnavailable(
                "Lago wallet void response had no transaction id".into(),
            )),
        }
    }

    async fn wallet_balance_credits(&self, customer_id: &str) -> AppResult<Credits> {
        self.wallet_balance_exact(customer_id).await
    }

    async fn tax_config(
        &self,
        customer_id: &str,
        subscription_id: &str,
    ) -> AppResult<LagoTaxConfig> {
        self.tax_config_in_batch(customer_id, subscription_id, &mut TaxBatch::default())
            .await
    }

    async fn tax_config_in_batch(
        &self,
        customer_id: &str,
        subscription_id: &str,
        batch: &mut TaxBatch,
    ) -> AppResult<LagoTaxConfig> {
        let customer_path = format!("customers/{}", urlencoding::encode(customer_id));
        let subscription_path = format!("subscriptions/{}", urlencoding::encode(subscription_id));
        let (customer, subscription) = tokio::try_join!(
            self.json_request(reqwest::Method::GET, &customer_path, None),
            self.json_request(reqwest::Method::GET, &subscription_path, None),
        )
        .map_err(lago_error_to_app)?;
        if customer
            .pointer("/customer/external_id")
            .and_then(Value::as_str)
            != Some(customer_id)
            || subscription
                .pointer("/subscription/external_id")
                .and_then(Value::as_str)
                != Some(subscription_id)
            || subscription
                .pointer("/subscription/external_customer_id")
                .and_then(Value::as_str)
                != Some(customer_id)
        {
            return Err(AppError::BillingProviderUnavailable(
                "Lago tax configuration owner mismatch".into(),
            ));
        }
        let entity_code = customer
            .pointer("/customer/billing_entity_code")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AppError::BillingProviderUnavailable(
                    "Lago customer billing entity is missing".into(),
                )
            })?;
        // Subscription plans may be customized while retaining the public code.
        // GET subscription includes its actual plan, charges and applied taxes.
        let plan = subscription
            .pointer("/subscription/plan")
            .cloned()
            .ok_or_else(|| {
                AppError::BillingProviderUnavailable("Lago subscription plan is missing".into())
            })?;
        let (read_at, billing_entity) = if let Some(hit) = batch
            .entities
            .get(entity_code)
            .filter(|(at, _)| *at > chrono::Utc::now() - batch.max_age)
        {
            hit.clone()
        } else {
            let entity = self
                .json_request(
                    reqwest::Method::GET,
                    &format!("billing_entities/{}", urlencoding::encode(entity_code)),
                    None,
                )
                .await
                .map_err(lago_error_to_app)?;
            let value = &entity["billing_entity"];
            if batch.epoch.is_some() && value.get("code").is_some_and(|code| code != entity_code) {
                return Err(AppError::BillingProviderUnavailable(
                    "Lago billing entity mismatch".into(),
                ));
            }
            let at = chrono::Utc::now();
            // A missing identity is never reusable. Bound retained data even
            // when a provider returns unexpectedly large entity metadata.
            if value["code"] == entity_code
                && batch.epoch.is_some()
                && super::taxes::parse_taxes(value).is_ok()
                && value.to_string().len() <= 64 * 1024
            {
                batch
                    .entities
                    .insert(entity_code.to_owned(), (at, value.clone()));
            }
            (at, value.clone())
        };
        batch.entity_read_at = Some(read_at);
        Ok(LagoTaxConfig {
            customer: customer["customer"].clone(),
            plan,
            billing_entity,
        })
    }

    async fn subscription_invoices(
        &self,
        customer_id: &str,
        page: u32,
        per_page: u32,
    ) -> AppResult<Value> {
        self.json_request(
            reqwest::Method::GET,
            &format!(
                "invoices?external_customer_id={}&invoice_type=subscription&status=finalized&page={page}&per_page={per_page}",
                urlencoding::encode(customer_id)
            ),
            None,
        )
        .await
        .map_err(lago_error_to_app)
    }

    async fn invoice_detail(&self, id: &str) -> AppResult<Option<Value>> {
        match self
            .json_request(
                reqwest::Method::GET,
                &format!("invoices/{}", urlencoding::encode(id)),
                None,
            )
            .await
        {
            Ok(raw) => Ok(raw.get("invoice").cloned()),
            Err(e) if e.status == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(e) => Err(lago_error_to_app(e)),
        }
    }

    async fn credit_invoices(&self, external_customer_id: &str) -> AppResult<Vec<InvoiceSummary>> {
        let value = self
            .json_request(
                reqwest::Method::GET,
                &format!(
                    "invoices?external_customer_id={}&invoice_type=credit&per_page=100",
                    urlencoding::encode(external_customer_id)
                ),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        Ok(value
            .get("invoices")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(invoice_summary_from_value)
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn invoice_summary(&self, lago_invoice_id: &str) -> AppResult<Option<InvoiceSummary>> {
        let path = format!("invoices/{}", urlencoding::encode(lago_invoice_id));
        match self.json_request(reqwest::Method::GET, &path, None).await {
            Ok(value) => Ok(value.get("invoice").and_then(invoice_summary_from_value)),
            Err(error) if error.status == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(lago_error_to_app(error)),
        }
    }

    async fn invoice_download_url(&self, lago_invoice_id: &str) -> AppResult<Option<String>> {
        // POST download triggers PDF generation when the document does not
        // exist yet; file_url stays null until Lago's worker finishes, so
        // retry briefly before reporting "still generating".
        let path = format!("invoices/{}/download", urlencoding::encode(lago_invoice_id));
        let mut attempt = 0;
        loop {
            attempt += 1;
            let value = self
                .json_request(reqwest::Method::POST, &path, None)
                .await
                .map_err(lago_error_to_app)?;
            let file_url = value
                .get("invoice")
                .and_then(|invoice| value_string(invoice, &["file_url"]))
                .filter(|url| !url.is_empty());
            if file_url.is_some() || attempt >= PAYMENT_URL_MAX_ATTEMPTS {
                return Ok(file_url);
            }
            tokio::time::sleep(Duration::from_millis(PAYMENT_URL_RETRY_DELAY_MS)).await;
        }
    }

    async fn plan_rates(&self, plan_code: &str) -> AppResult<PlanRates> {
        let path = format!("plans/{}", urlencoding::encode(plan_code));
        let value = self
            .json_request(reqwest::Method::GET, &path, None)
            .await
            .map_err(lago_error_to_app)?;
        let charges = value
            .get("plan")
            .and_then(|plan| plan.get("charges"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut rates = Vec::new();
        let mut rejected = Vec::new();
        for charge in &charges {
            let Some(code) = value_string(charge, &["billable_metric_code"]).or_else(|| {
                charge
                    .get("billable_metric")
                    .and_then(|metric| value_string(metric, &["code"]))
            }) else {
                continue;
            };
            let model = value_string(charge, &["charge_model"]).unwrap_or_default();
            if model != "standard" {
                tracing::warn!(
                    metric_code = %code,
                    charge_model = %model,
                    "Skipping non-standard Lago charge in rate cache refresh"
                );
                continue;
            }
            let amount = charge
                .get("properties")
                .and_then(|properties| properties.get("amount"))
                .and_then(|amount| match amount {
                    Value::String(value) => Some(value.clone()),
                    Value::Number(value) => Some(value.to_string()),
                    _ => None,
                });
            let pico = amount
                .as_deref()
                .and_then(|value| value.parse::<Credits>().ok())
                .filter(|amount| *amount >= Credits::ZERO)
                .and_then(|amount| i64::try_from(amount.pico()).ok())
                .filter(|p| *p <= super::amounts::MAX_PRICE_PICO);
            let Some(pico) = pico else {
                tracing::error!(metric_code = %code, "Lago charge has an invalid exact rate; metric disabled");
                rejected.push(code);
                continue;
            };
            let micros = pico / 1_000_000;
            rates.push(PlanRate {
                lago_metric_code: code,
                credits_per_unit_micros: micros,
                credits_per_unit_pico: Some(pico),
            });
        }
        rates.retain(|rate| !rejected.contains(&rate.lago_metric_code));
        Ok(PlanRates { rates, rejected })
    }

    async fn plan_charges(&self, plan_code: &str) -> AppResult<Vec<Value>> {
        let response = self
            .json_request(
                reqwest::Method::GET,
                &format!("plans/{}", urlencoding::encode(plan_code)),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        response
            .get("plan")
            .and_then(|plan| plan.get("charges"))
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                AppError::BillingProviderUnavailable(
                    "Lago plan readback has no charge array".into(),
                )
            })
    }

    async fn sync_standard_charge(
        &self,
        plan_code: &str,
        input: &ServicePriceSync,
    ) -> AppResult<()> {
        let metric_path = format!(
            "billable_metrics/{}",
            urlencoding::encode(&input.metric_code)
        );
        let metric = match self
            .json_request(reqwest::Method::GET, &metric_path, None)
            .await
        {
            Ok(value) => value,
            Err(error) if error.status == Some(StatusCode::NOT_FOUND) => {
                let body = json!({
                    "billable_metric": {
                        "name": input.metric_name,
                        "code": input.metric_code,
                        "description": input.metric_description,
                        "aggregation_type": "sum_agg",
                        "field_name": "quantity",
                        "recurring": false,
                    }
                });
                self.json_request(reqwest::Method::POST, "billable_metrics", Some(body))
                    .await
                    .map_err(lago_error_to_app)?
            }
            Err(error) => return Err(lago_error_to_app(error)),
        };
        let metric = metric.get("billable_metric").unwrap_or(&metric);
        let metric_id = value_string(metric, &["lago_id", "id"]).ok_or_else(|| {
            AppError::BillingProviderUnavailable(
                "Lago billable metric response did not include an id".to_string(),
            )
        })?;
        let aggregation = value_string(metric, &["aggregation_type"]).unwrap_or_default();
        let field_name = value_string(metric, &["field_name"]).unwrap_or_default();
        if aggregation != "sum_agg" || field_name != "quantity" {
            return Err(AppError::BillingProviderUnavailable(format!(
                "Lago metric '{}' exists with incompatible aggregation; expected sum_agg(quantity)",
                input.metric_code
            )));
        }

        // Names and descriptions remain NyxID-owned too. Lago does not allow
        // changing aggregation semantics once a metric has attached usage,
        // so only descriptive fields are updated on an existing metric.
        self.json_request(
            reqwest::Method::PUT,
            &metric_path,
            Some(json!({
                "billable_metric": {
                    "name": input.metric_name,
                    "description": input.metric_description,
                }
            })),
        )
        .await
        .map_err(lago_error_to_app)?;

        let plan_path = format!("plans/{}", urlencoding::encode(plan_code));
        let plan = self
            .json_request(reqwest::Method::GET, &plan_path, None)
            .await
            .map_err(lago_error_to_app)?;
        // Lago has no charge-scoped plan endpoint. PUT /plans/{code} replaces
        // the complete charges array, so the update payload must round-trip
        // every unrelated charge (including its update `id`) and every plan
        // field returned by GET. A newly inserted charge intentionally has no
        // id; Lago assigns it during this plan update.
        let body = plan_update_with_standard_charge(&plan, &metric_id, input)?;
        self.json_request(reqwest::Method::PUT, &plan_path, Some(body))
            .await
            .map_err(lago_error_to_app)?;
        let charges = self.plan_charges(plan_code).await?;
        if !standard_charge_matches(&charges, &input.metric_code, Some(input)) {
            return Err(AppError::Conflict(
                "Lago plan charge readback disagrees with the desired price; retry pending".into(),
            ));
        }
        Ok(())
    }

    async fn remove_standard_charge(&self, plan_code: &str, metric_code: &str) -> AppResult<()> {
        let plan_path = format!("plans/{}", urlencoding::encode(plan_code));
        let plan = self
            .json_request(reqwest::Method::GET, &plan_path, None)
            .await
            .map_err(lago_error_to_app)?;
        let Some(body) = plan_update_without_metric_charge(&plan, metric_code)? else {
            return Ok(());
        };
        self.json_request(reqwest::Method::PUT, &plan_path, Some(body))
            .await
            .map_err(lago_error_to_app)?;
        let charges = self.plan_charges(plan_code).await?;
        if !standard_charge_matches(&charges, metric_code, None) {
            return Err(AppError::Conflict(
                "Lago plan removal readback still contains the charge; retry pending".into(),
            ));
        }
        Ok(())
    }
}

impl LagoClient {
    /// Wait for the invoice of a freshly created wallet transaction to be
    /// attached and finalized. Lago does both asynchronously (typically
    /// within a couple of seconds), and requesting the payment URL earlier
    /// bakes the draft state into the checkout session.
    async fn await_topup_invoice_finalized(
        &self,
        wallet_id: &str,
        transaction: &WalletTopUpTransaction,
    ) -> AppResult<String> {
        let mut invoice_id = transaction.lago_invoice_id.clone();
        let mut attempt = 0;
        loop {
            attempt += 1;
            if invoice_id.is_none() {
                invoice_id = self
                    .find_transaction_invoice_id(wallet_id, &transaction.wallet_transaction_id)
                    .await?;
            }
            if let Some(id) = invoice_id.as_deref() {
                let value = self
                    .json_request(
                        reqwest::Method::GET,
                        &format!("invoices/{}", urlencoding::encode(id)),
                        None,
                    )
                    .await
                    .map_err(lago_error_to_app)?;
                let status = value
                    .get("invoice")
                    .and_then(|invoice| value_string(invoice, &["status"]))
                    .unwrap_or_default();
                if status == "finalized" {
                    return Ok(id.to_string());
                }
            }
            if attempt >= INVOICE_FINALIZE_MAX_ATTEMPTS {
                return Err(AppError::BillingProviderUnavailable(
                    "Lago top-up invoice was not finalized in time; retry the top-up".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(INVOICE_FINALIZE_RETRY_DELAY_MS)).await;
        }
    }

    /// Resolve the invoice id of a wallet transaction whose create response
    /// did not carry one yet (invoice attachment is asynchronous).
    async fn find_transaction_invoice_id(
        &self,
        wallet_id: &str,
        wallet_transaction_id: &str,
    ) -> AppResult<Option<String>> {
        let value = self
            .json_request(
                reqwest::Method::GET,
                &format!(
                    "wallets/{}/wallet_transactions?per_page=50",
                    urlencoding::encode(wallet_id)
                ),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        Ok(value
            .get("wallet_transactions")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| {
                        value_string(item, &["lago_id"]).as_deref() == Some(wallet_transaction_id)
                    })
                    .and_then(|item| value_string(item, &["lago_invoice_id"]))
            }))
    }

    async fn get_wallet_by_customer_id(&self, customer_id: &str) -> AppResult<Option<LagoWallet>> {
        let value = self
            .json_request(
                reqwest::Method::GET,
                &format!(
                    "wallets?external_customer_id={}",
                    urlencoding::encode(customer_id)
                ),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        Ok(extract_active_wallet(&value))
    }

    async fn generate_wallet_transaction_payment_url(
        &self,
        wallet_transaction_id: &str,
    ) -> AppResult<WalletTransactionPaymentDetails> {
        let path = format!(
            "wallet_transactions/{}/payment_url",
            urlencoding::encode(wallet_transaction_id)
        );
        let mut attempt = 0;
        let value = loop {
            attempt += 1;
            match self.json_request(reqwest::Method::POST, &path, None).await {
                Ok(value) => break value,
                // Lago attaches the invoice to a wallet transaction
                // asynchronously: immediately after creation, the payment
                // URL endpoint rejects with this code until Lago's worker
                // catches up. Retry briefly before surfacing the error.
                Err(error)
                    if attempt < PAYMENT_URL_MAX_ATTEMPTS
                        && error.status == Some(StatusCode::UNPROCESSABLE_ENTITY)
                        && error
                            .message
                            .contains("wallet_transaction_has_no_attached_invoice") =>
                {
                    tracing::debug!(
                        wallet_transaction_id,
                        attempt,
                        "Lago invoice not attached yet; retrying payment URL"
                    );
                    tokio::time::sleep(Duration::from_millis(PAYMENT_URL_RETRY_DELAY_MS)).await;
                }
                Err(error) => return Err(lago_error_to_app(error)),
            }
        };
        extract_wallet_transaction_payment_details(&value).ok_or_else(|| {
            AppError::BillingProviderUnavailable(
                "Lago wallet transaction payment URL response did not include a payment URL"
                    .to_string(),
            )
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnerProvisionInput {
    pub external_customer_id: String,
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LagoWallet {
    pub id: String,
    pub balance_credits: Credits,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTopUpInput {
    pub external_id: String,
    pub amount_credits: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTopUpCheckout {
    pub wallet_transaction_id: String,
    pub lago_invoice_id: Option<String>,
    pub payment_url: String,
    pub payment_provider: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTopUpTransaction {
    pub wallet_transaction_id: String,
    pub lago_invoice_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletExpiryInput {
    pub operation_id: String,
    pub wallet_id: String,
    pub lots: Vec<WalletTransferLotInput>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletExpiryReceipt {
    pub operation_id: String,
    pub wallet_id: String,
    pub status: String,
    pub transaction_id: String,
    pub amount_credits: Credits,
    pub lots: Vec<WalletTransferLotInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTransferLotInput {
    pub source_transaction_id: String,
    pub amount_credits: Credits,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTransferInput {
    pub operation_id: String,
    pub source_wallet_id: String,
    pub destination_wallet_id: String,
    pub amount_credits: Credits,
    pub currency: String,
    pub rate_amount: String,
    pub source_lot_allocations: Vec<WalletTransferLotInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTransferReceiptLot {
    pub source_transaction_id: String,
    pub destination_transaction_id: String,
    pub original_settled_at: chrono::DateTime<chrono::Utc>,
    pub amount_credits: Credits,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTransferReceipt {
    pub lago_id: String,
    pub operation_id: String,
    pub status: String,
    pub currency: String,
    pub rate_amount: String,
    pub amount_credits: Credits,
    pub source_wallet_id: String,
    pub destination_wallet_id: String,
    pub source_transaction_id: String,
    pub source_balance_credits: Credits,
    pub destination_balance_credits: Credits,
    pub allocated_lots: Vec<WalletTransferReceiptLot>,
    pub committed_at: chrono::DateTime<chrono::Utc>,
}

fn parse_wallet_expiry_receipt(payload: Value) -> AppResult<WalletExpiryReceipt> {
    if payload["wallet_expiration"]["status"].as_str() == Some("rejected") {
        return Err(AppError::ValidationError(
            "Provider rejected expiry eligibility".into(),
        ));
    }
    serde_json::from_value(
        payload
            .get("wallet_expiration")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| AppError::Conflict("Provider returned an invalid expiry receipt".into()))
}

fn expiry_error(error: LagoError) -> AppError {
    match error.status {
        Some(StatusCode::UNPROCESSABLE_ENTITY)
            if error.code.as_deref() == Some("immutable_operation_rejected") =>
        {
            AppError::ValidationError("Provider rejected expiry eligibility".into())
        }
        Some(
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED,
        ) => {
            AppError::CreditTransferUnsupported("Provider does not support targeted expiry".into())
        }
        Some(StatusCode::CONFLICT) => {
            AppError::Conflict("Provider expiry identity conflicts".into())
        }
        _ => AppError::BillingProviderUnavailable("Provider expiry receipt is unavailable".into()),
    }
}

fn parse_wallet_transfer_receipt(payload: Value) -> AppResult<WalletTransferReceipt> {
    if payload["wallet_transfer"]["status"].as_str() == Some("rejected") {
        return Err(AppError::ValidationError(
            "Provider rejected transfer eligibility".into(),
        ));
    }
    serde_json::from_value(
        payload
            .get("wallet_transfer")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| AppError::Conflict("Provider returned an invalid transfer receipt".into()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LagoWalletTransaction {
    pub id: String,
    pub status: String,
    pub transaction_status: String,
    pub transaction_type: String,
    pub credit_amount: Credits,
    pub remaining_credit: Option<Credits>,
    pub name: Option<String>,
    pub reversed_purchase_transaction_id: Option<String>,
    pub settled_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WalletTransactionPaymentDetails {
    pub payment_url: String,
    pub payment_provider: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LagoEvent {
    pub transaction_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_customer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_subscription_id: Option<String>,
    pub code: String,
    pub timestamp: i64,
    pub properties: LagoEventProperties,
}

impl LagoEvent {
    pub fn from_usage_row(
        row: &crate::models::usage_meter::UsageMeterRow,
        subscription_id: Option<String>,
    ) -> Option<Self> {
        let quantity = row.quantity?;
        let quantity = match row
            .funding
            .as_ref()
            .and_then(|funding| funding.lago_billable_quantity_micros)
        {
            Some(micros) if super::sandbox_usage::delivery::is_raw_origin(row) => {
                decimal_quantity_value(micros)
            }
            Some(micros) => decimal_quantity_value(micros.max(0)),
            None if super::sandbox_usage::delivery::is_raw_origin(row) => {
                serde_json::Value::from(quantity)
            }
            None => serde_json::Value::from(quantity.max(0)),
        };
        let properties = LagoEventProperties {
            quantity,
            model: row.model.clone(),
            service_code: row.service_slug.clone(),
            layer: Some(row.layer.as_transaction_suffix().to_string()),
        };

        Some(Self {
            transaction_id: row.transaction_id.clone(),
            external_customer_id: if subscription_id.is_some() {
                None
            } else {
                Some(row.billing_owner_id.clone())
            },
            external_subscription_id: subscription_id,
            code: row.lago_metric_code.clone(),
            timestamp: row.finalized_at.unwrap_or(row.updated_at).timestamp(),
            properties,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LagoEventProperties {
    pub quantity: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
}

fn decimal_quantity_value(micros: i64) -> serde_json::Value {
    if micros % 1_000_000 == 0 {
        return serde_json::Value::from(micros / 1_000_000);
    }
    // Lago's event API examples encode numeric custom properties as strings,
    // and sum_agg casts the configured field to a decimal before aggregation:
    // https://getlago.com/docs/api-reference/events/create
    // Keep whole quantities as JSON numbers for backward compatibility, but
    // use a string for fractional units so no precision passes through f64.
    let sign = if micros < 0 { "-" } else { "" };
    let whole = micros.unsigned_abs() / 1_000_000;
    let fractional = micros.unsigned_abs() % 1_000_000;
    serde_json::Value::String(format!("{sign}{whole}.{fractional:06}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LagoAck {
    pub transaction_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LagoUsage {
    pub customer_id: String,
    pub subscription_id: String,
    pub raw: Value,
}

fn parse_entitlements(value: &Value) -> Vec<Entitlement> {
    value
        .get("entitlements")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    value_string(item, &["code", "feature_code"]).map(|code| Entitlement {
                        code,
                        raw: item.clone(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entitlement {
    pub code: String,
    pub raw: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LagoErrorKind {
    Duplicate,
    DeadLetter,
    Retry,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LagoError {
    pub status: Option<StatusCode>,
    pub code: Option<String>,
    pub code_conflict: bool,
    // Additional evidence from a single-event POST. Keep general classification unchanged.
    pub(super) transaction_id_conflict: bool,
    pub(super) closed_period: bool,
    pub message: String,
    pub kind: LagoErrorKind,
}

impl LagoError {
    pub fn retry(message: impl Into<String>) -> Self {
        Self {
            status: None,
            code: None,
            code_conflict: false,
            transaction_id_conflict: false,
            closed_period: false,
            message: message.into(),
            kind: LagoErrorKind::Retry,
        }
    }

    pub fn dead_letter(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: Some(StatusCode::UNPROCESSABLE_ENTITY),
            code: Some(code.into()),
            code_conflict: false,
            transaction_id_conflict: false,
            closed_period: false,
            message: message.into(),
            kind: LagoErrorKind::DeadLetter,
        }
    }

    pub fn duplicate(message: impl Into<String>) -> Self {
        Self {
            status: Some(StatusCode::UNPROCESSABLE_ENTITY),
            code: Some("transaction_id_taken".to_string()),
            code_conflict: false,
            transaction_id_conflict: false,
            closed_period: false,
            message: message.into(),
            kind: LagoErrorKind::Duplicate,
        }
    }

    fn from_reqwest(error: reqwest::Error) -> Self {
        Self {
            status: error.status(),
            code: None,
            code_conflict: false,
            transaction_id_conflict: false,
            closed_period: false,
            message: error.to_string(),
            kind: LagoErrorKind::Unavailable,
        }
    }

    fn from_response(status: StatusCode, json: Value, raw_text: String) -> Self {
        // v1.50 Wallet#unique_code_per_customer adds :taken, translated to
        // error_details.code = ["value_already_exist"] in the 422 response.
        let code_conflict = status == StatusCode::UNPROCESSABLE_ENTITY
            && json
                .pointer("/error_details/code")
                .and_then(Value::as_array)
                .is_some_and(|codes| codes.iter().any(|code| code == "value_already_exist"));
        let code = lago_error_code(&json);
        // Keep Lago's error_details in the message: a bare "Unprocessable
        // Entity" hides which field validation failed.
        let message = match (lago_error_message(&json), json.get("error_details")) {
            (Some(message), Some(details)) if !details.is_null() => {
                format!("{message}: {details}")
            }
            (Some(message), _) => message,
            (None, _) => raw_text,
        };
        let kind = classify_lago_failure(status, code.as_deref(), &json);
        Self {
            status: Some(status),
            code,
            code_conflict,
            transaction_id_conflict: status == StatusCode::UNPROCESSABLE_ENTITY
                && json
                    .pointer("/error_details/transaction_id")
                    .and_then(Value::as_array)
                    .is_some_and(|codes| codes.len() == 1 && codes[0] == "value_already_exist"),
            closed_period: status.is_client_error() && body_contains(&json, "closed_period"),
            message,
            kind,
        }
    }

    pub fn is_conflict_like(&self) -> bool {
        // A 422 is a conflict only when classification saw a duplicate
        // indicator in the body; other validation errors (e.g. a missing
        // required field) must surface instead of being read back as an
        // existing resource.
        self.status == Some(StatusCode::CONFLICT) || self.kind == LagoErrorKind::Duplicate
    }
}

fn classify_dispatch<T>(error: LagoError) -> ProviderDispatch<T> {
    if error.status == Some(StatusCode::CONFLICT) || error.code_conflict {
        ProviderDispatch::AlreadyExists(lago_error_to_app(error))
    } else if error.status.is_some_and(|status| status.is_client_error()) {
        // Including 429: the provider rejected this attempt before applying it.
        ProviderDispatch::Refused(lago_error_to_app(error))
    } else {
        // Transport failure, 5xx, and non-success responses without a refusal.
        ProviderDispatch::Ambiguous(lago_error_to_app(error))
    }
}

pub fn classify_lago_failure(
    status: StatusCode,
    code: Option<&str>,
    body: &Value,
) -> LagoErrorKind {
    // These say nothing about the event itself: our access, a timeout or load.
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::REQUEST_TIMEOUT
                | StatusCode::TOO_MANY_REQUESTS
        )
    {
        return LagoErrorKind::Retry;
    }

    if status == StatusCode::UNPROCESSABLE_ENTITY {
        if matches!(code, Some("transaction_id_taken"))
            || body_contains(body, "value_already_exist")
        {
            return LagoErrorKind::Duplicate;
        }
        if matches!(
            code,
            Some(
                "billable_metric_not_found"
                    | "subscription_not_found"
                    | "customer_not_found"
                    | "invalid_subscription"
                    | "closed_period"
                    | "wallet_not_found"
            )
        ) || body_contains_any(
            body,
            &[
                "billable_metric_not_found",
                "subscription_not_found",
                "customer_not_found",
                "closed_period",
                "terminated",
            ],
        ) {
            return LagoErrorKind::DeadLetter;
        }
    }

    if status.is_client_error() {
        LagoErrorKind::DeadLetter
    } else {
        LagoErrorKind::Retry
    }
}

pub fn subscription_external_id(customer_id: &str, plan_code: &str) -> String {
    format!("{}:{}", customer_id, plan_code)
}

fn lago_error_to_app(error: LagoError) -> AppError {
    AppError::BillingProviderUnavailable(error.message)
}

/// Preserve provider decimal tokens before any floating-point conversion.
/// Integral JSON values retain their usual type; fractional or oversized
/// numbers become decimal strings, which the Lago amount/quantity readers
/// accept. Keeping this local avoids serde_json's global arbitrary_precision
/// feature, whose private number serialization is incompatible with BSON.
fn parse_lago_json(input: &str) -> Result<Value, serde_json::Error> {
    fn decode(raw: &serde_json::value::RawValue) -> Result<Value, serde_json::Error> {
        let text = raw.get();
        match text.as_bytes()[0] {
            b'{' => {
                let fields: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
                    serde_json::from_str(text)?;
                fields
                    .into_iter()
                    .map(|(key, value)| Ok((key, decode(&value)?)))
                    .collect::<Result<serde_json::Map<_, _>, _>>()
                    .map(Value::Object)
            }
            b'[' => {
                let items: Vec<Box<serde_json::value::RawValue>> = serde_json::from_str(text)?;
                items
                    .into_iter()
                    .map(|value| decode(&value))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Value::Array)
            }
            b'-' | b'0'..=b'9' => Ok(text
                .parse::<i64>()
                .map(Value::from)
                .or_else(|_| text.parse::<u64>().map(Value::from))
                .unwrap_or_else(|_| Value::String(text.to_string()))),
            _ => serde_json::from_str(text),
        }
    }
    decode(serde_json::from_str::<&serde_json::value::RawValue>(input)?)
}

fn value_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(ToString::to_string)
}

fn lago_error_code(value: &Value) -> Option<String> {
    value_string(value, &["code", "error_code"])
}

fn lago_error_message(value: &Value) -> Option<String> {
    value_string(value, &["message", "error"])
}

pub fn extract_wallet_balance_credits(value: &Value) -> Option<Credits> {
    find_wallet_object(value).and_then(|wallet| {
        json_credits_path(
            wallet,
            &[
                // OSS Lago's ongoing balance refresh is premium-gated and can
                // be stale. Use the settled balance, then subtract accrued
                // current_usage in reconciliation and expiry accounting.
                "credits_balance",
                "credits_ongoing_balance",
                "credits_ongoing_usage_balance",
                "ongoing_balance",
                "balance_credits",
                "amount",
            ],
        )
    })
}

/// Parse one Lago invoice object into the trimmed summary shape.
fn invoice_summary_from_value(value: &Value) -> Option<InvoiceSummary> {
    Some(InvoiceSummary {
        lago_id: value_string(value, &["lago_id"])?,
        number: value_string(value, &["number"]).unwrap_or_default(),
        total_amount_cents: value
            .get("total_amount_cents")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        status: value_string(value, &["status"]).unwrap_or_default(),
        payment_status: value_string(value, &["payment_status"]).unwrap_or_default(),
        external_customer_id: value
            .get("customer")
            .and_then(|customer| value_string(customer, &["external_id"])),
        issuing_date: value_string(value, &["issuing_date"]),
    })
}

/// Parse a nonnegative provider amount without rounding or floating point.
fn decimal_credits(amount: &str) -> Option<Credits> {
    amount
        .trim()
        .parse::<Credits>()
        .ok()
        .filter(|amount| *amount >= Credits::ZERO)
}

/// Convert currency cents to credits (Lago wallet rate_amount = 1). Missing
/// accrued usage is zero; a present malformed amount fails the refresh closed.
pub fn extract_current_usage_credits(value: &Value) -> AppResult<Credits> {
    let usage = value.get("customer_usage").unwrap_or(value);
    let Some(value) = usage
        .get("total_amount_cents")
        .or_else(|| usage.get("amount_cents"))
    else {
        return Ok(Credits::ZERO);
    };
    let cents = match value {
        Value::String(value) => decimal_credits(value),
        Value::Number(value) => decimal_credits(&value.to_string()),
        _ => None,
    }
    .ok_or_else(|| {
        AppError::BillingProviderUnavailable("invalid Lago accrued usage amount".into())
    })?;
    if cents.pico() % 100 != 0 {
        return Err(AppError::BillingProviderUnavailable(
            "Lago accrued usage exceeds credit precision".into(),
        ));
    }
    Ok(Credits::from_pico(cents.pico() / 100)?)
}

/// Pick the first non-terminated wallet from a Lago wallets list response.
/// Lago keeps terminated wallets in the collection and may list them before
/// the active one; wallets without a status field count as active. Returns
/// None when the response is not a wallets list.
fn active_wallet_value(value: &Value) -> Option<&Value> {
    match value.get("wallets") {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.is_object())
            .find(|item| item.get("status").and_then(Value::as_str) != Some("terminated")),
        _ => None,
    }
}

// Only a bound active wallet with exact settled credit can supply a pair.
fn parse_wallet_reading(
    value: &Value,
    customer: &str,
    expected: Option<&str>,
) -> Option<WalletReading> {
    let wallet = active_wallet_value(value)?;
    let id = wallet.get("lago_id")?.as_str()?;
    if id.trim().is_empty()
        || expected.is_some_and(|bound| bound != id)
        || customer.trim().is_empty()
        || wallet.get("status")?.as_str()? != "active"
        || wallet.get("external_customer_id")?.as_str()? != customer
    {
        return None;
    }
    let amount = |key: &str| match wallet.get(key)? {
        Value::String(s) => decimal_credits(s),
        Value::Number(n) => decimal_credits(&n.to_string()),
        _ => None,
    };
    let balance = amount("credits_balance")?;
    Some(WalletReading {
        balance,
        binding_mismatch: false,
        pair: amount("consumed_credits").map(|consumed| WalletPair {
            wallet_id: id.to_owned(),
            settled: balance,
            consumed,
        }),
    })
}

/// Extract a wallet from a Lago wallets list, skipping terminated entries.
pub fn extract_active_wallet(value: &Value) -> Option<LagoWallet> {
    if matches!(value.get("wallets"), Some(Value::Array(_))) {
        return active_wallet_value(value).and_then(extract_wallet);
    }
    extract_wallet(value)
}

/// Extract a balance from a Lago wallets list, skipping terminated entries.
pub fn extract_active_wallet_balance_credits(value: &Value) -> Option<Credits> {
    if matches!(value.get("wallets"), Some(Value::Array(_))) {
        return active_wallet_value(value).and_then(extract_wallet_balance_credits);
    }
    extract_wallet_balance_credits(value)
}

pub fn extract_wallet(value: &Value) -> Option<LagoWallet> {
    let wallet = find_wallet_object(value)?;
    let id =
        value_string(wallet, &["id", "lago_id", "wallet_id", "lago_wallet_id"]).or_else(|| {
            find_string_by_keys(wallet, &["id", "lago_id", "wallet_id", "lago_wallet_id"])
        })?;
    let balance_credits = extract_wallet_balance_credits(wallet)?;
    Some(LagoWallet {
        id,
        balance_credits,
    })
}

pub fn extract_wallet_topup_transaction(value: &Value) -> Option<WalletTopUpTransaction> {
    let transaction = find_wallet_transaction_object(value).unwrap_or(value);
    let wallet_transaction_id = find_string_by_keys(
        transaction,
        &[
            "id",
            "lago_id",
            "wallet_transaction_id",
            "lago_wallet_transaction_id",
        ],
    )?;
    let lago_invoice_id = find_string_by_keys(
        transaction,
        &[
            "lago_invoice_id",
            "invoice_id",
            "invoice_lago_id",
            "lago_invoice_external_id",
        ],
    );

    Some(WalletTopUpTransaction {
        wallet_transaction_id,
        lago_invoice_id,
    })
}

fn wallet_transaction_from_value(value: &Value) -> Option<LagoWalletTransaction> {
    let created_at = value_string(value, &["created_at"])?
        .parse::<chrono::DateTime<chrono::Utc>>()
        .ok()?;
    Some(LagoWalletTransaction {
        id: value_string(value, &["lago_id", "id"])?,
        status: value_string(value, &["status"]).unwrap_or_default(),
        transaction_status: value_string(value, &["transaction_status"]).unwrap_or_default(),
        transaction_type: value_string(value, &["transaction_type"]).unwrap_or_default(),
        credit_amount: match value.get("credit_amount")? {
            Value::String(value) => decimal_credits(value)?,
            Value::Number(value) => decimal_credits(&value.to_string())?,
            _ => return None,
        },
        remaining_credit: match value.get("remaining_credit_amount") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(decimal_credits(value)?),
            Some(Value::Number(value)) => Some(decimal_credits(&value.to_string())?),
            _ => return None,
        },
        name: value_string(value, &["name"]),
        reversed_purchase_transaction_id: value
            .get("metadata")
            .and_then(Value::as_array)
            .and_then(|metadata| {
                metadata
                    .iter()
                    .find(|field| field["key"] == "nyxid_reversed_purchase_transaction_id")
            })
            .and_then(|field| value_string(field, &["value"])),
        settled_at: value_string(value, &["settled_at"])
            .and_then(|value| value.parse::<chrono::DateTime<chrono::Utc>>().ok()),
        created_at,
    })
}

pub fn purchased_credit_expiry_transaction_name(operation_id: &str) -> String {
    format!("NyxID purchased-credit expiry {operation_id}")
}

fn credits_to_lago_void_amount(amount: Credits) -> AppResult<String> {
    if amount <= Credits::ZERO || amount.pico() % 10_000_000 != 0 {
        return Err(AppError::Internal(
            "Lago void must be positive and exactly representable at five decimals".into(),
        ));
    }
    Ok(amount.to_string())
}

pub fn extract_wallet_transaction_payment_details(
    value: &Value,
) -> Option<WalletTransactionPaymentDetails> {
    let details = value.get("wallet_transaction_payment_details")?;
    let payment_url = value_string(details, &["payment_url"])?;
    let payment_provider = value_string(details, &["payment_provider"])?;

    Some(WalletTransactionPaymentDetails {
        payment_url,
        payment_provider,
    })
}

fn find_wallet_object(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map.keys().any(|key| {
                matches!(
                    key.as_str(),
                    "credits_balance"
                        | "credits_ongoing_balance"
                        | "credits_ongoing_usage_balance"
                        | "ongoing_balance"
                        | "balance_credits"
                        | "amount"
                )
            }) {
                return Some(value);
            }

            if let Some(wallet) = map.get("wallet") {
                if wallet.is_object() {
                    return Some(wallet);
                }
                if let Some(found) = find_wallet_object(wallet) {
                    return Some(found);
                }
            }
            if let Some(wallets) = map.get("wallets") {
                match wallets {
                    Value::Array(items) => {
                        if let Some(wallet) = items.iter().find(|item| item.is_object()) {
                            return Some(wallet);
                        }
                    }
                    Value::Object(_) => return Some(wallets),
                    _ => {}
                }
                if let Some(found) = find_wallet_object(wallets) {
                    return Some(found);
                }
            }

            map.values().find_map(find_wallet_object)
        }
        Value::Array(items) => items.iter().find_map(find_wallet_object),
        _ => None,
    }
}

fn find_wallet_transaction_object(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map.keys().any(|key| {
                matches!(
                    key.as_str(),
                    "payment_url"
                        | "checkout_url"
                        | "hosted_payment_url"
                        | "hosted_invoice_url"
                        | "invoice_url"
                        | "lago_invoice_id"
                        | "invoice_id"
                        | "transaction_status"
                        | "transaction_type"
                        | "credit_amount"
                        | "invoice_requires_successful_payment"
                )
            }) {
                return Some(value);
            }

            for key in ["wallet_transaction", "wallet_transactions", "transaction"] {
                if let Some(found) = map.get(key).and_then(find_wallet_transaction_object) {
                    return Some(found);
                }
            }

            map.values().find_map(find_wallet_transaction_object)
        }
        Value::Array(items) => items.iter().find_map(find_wallet_transaction_object),
        _ => None,
    }
}

fn find_string_by_keys(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(found) = map
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    return Some(found.to_string());
                }
            }
            map.values()
                .find_map(|inner| find_string_by_keys(inner, keys))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|inner| find_string_by_keys(inner, keys)),
        _ => None,
    }
}

fn body_contains(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(s) => s.eq_ignore_ascii_case(needle) || s.contains(needle),
        Value::Array(items) => items.iter().any(|item| body_contains(item, needle)),
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| key.contains(needle) || body_contains(value, needle)),
        _ => false,
    }
}

fn body_contains_any(value: &Value, needles: &[&str]) -> bool {
    needles.iter().any(|needle| body_contains(value, needle))
}

fn json_credits_path(value: &Value, keys: &[&str]) -> Option<Credits> {
    match value {
        Value::Object(map) => keys
            .iter()
            .find_map(|key| map.get(*key).filter(|value| !value.is_null()))
            .and_then(|value| json_credits_path(value, keys)),
        Value::String(value) => value.parse().ok(),
        Value::Number(value) => value.to_string().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::models::credits::Credits;
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    use super::{
        LagoApi, LagoClient, LagoError, LagoErrorKind, LagoEvent, LagoEventProperties,
        OwnerProvisionInput, PlanRate, ServicePriceSync, WALLET_TRANSACTION_PAGE_SIZE,
        classify_lago_failure, decimal_credits, extract_active_wallet,
        extract_wallet_balance_credits,
    };

    /// The provider runbook provisions a private real Rails fixture for this
    /// opt-in test. It is deliberately excluded from ordinary offline suites.
    #[tokio::test]
    #[ignore = "requires the isolated pinned Rails/PostgreSQL provider fixture"]
    async fn real_provider_bridge() {
        use super::{WalletExpiryInput, WalletTransferInput, WalletTransferLotInput};
        use crate::errors::AppError;
        let fixture_path =
            std::env::var("NYXID_PROVIDER_BRIDGE_FIXTURE").expect("isolated bridge fixture path");
        let fixture: Value =
            serde_json::from_slice(&std::fs::read(fixture_path).expect("isolated bridge fixture"))
                .expect("fixture JSON");
        let field = |name: &str| fixture[name].as_str().unwrap().to_owned();
        let url = std::env::var("NYXID_PROVIDER_BRIDGE_URL").expect("isolated bridge URL");
        assert!(url.starts_with("http://127.0.0.1:"));
        let client = LagoClient::new(url, field("api_key")).unwrap();
        let input = WalletTransferInput {
            operation_id: uuid::Uuid::new_v4().to_string(),
            source_wallet_id: field("source_wallet_id"),
            destination_wallet_id: field("destination_wallet_id"),
            amount_credits: "1.23".parse().unwrap(),
            currency: "USD".into(),
            rate_amount: "1".into(),
            source_lot_allocations: vec![WalletTransferLotInput {
                source_transaction_id: field("source_lot_id"),
                amount_credits: "1.23".parse().unwrap(),
            }],
        };
        assert!(matches!(
            client.create_wallet_transfer(&input).await,
            Err(AppError::CreditTransferUnsupported(_))
        ));
        let client = client.with_wallet_transfers(true);
        assert!(
            client
                .wallet_transfer_eligible(&input.source_wallet_id)
                .await
                .unwrap()
        );
        assert!(
            client
                .wallet_transfer_eligible(&input.destination_wallet_id)
                .await
                .unwrap()
        );
        assert!(
            client
                .wallet_transfer_receipt(&input.operation_id)
                .await
                .unwrap()
                .is_none()
        );
        let receipt = client.create_wallet_transfer(&input).await.unwrap();
        assert_eq!(receipt.amount_credits, input.amount_credits);
        assert_eq!(receipt.source_balance_credits, "8.77".parse().unwrap());
        assert_eq!(receipt.destination_balance_credits, "6.23".parse().unwrap());
        assert_eq!(
            receipt.allocated_lots[0].source_transaction_id,
            field("source_lot_id")
        );
        assert_eq!(
            client
                .wallet_transfer_receipt(&input.operation_id)
                .await
                .unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(
            client.create_wallet_transfer(&input).await.unwrap(),
            receipt
        );
        let mut changed = input.clone();
        changed.amount_credits = Credits::from_whole(2);
        changed.source_lot_allocations[0].amount_credits = changed.amount_credits;
        assert!(matches!(
            client.create_wallet_transfer(&changed).await,
            Err(AppError::Conflict(_))
        ));
        let expiry = WalletExpiryInput {
            operation_id: uuid::Uuid::new_v4().to_string(),
            wallet_id: input.destination_wallet_id,
            lots: vec![WalletTransferLotInput {
                source_transaction_id: field("expired_lot_id"),
                amount_credits: Credits::from_whole(5),
            }],
        };
        assert!(
            client
                .wallet_expiration_receipt(&expiry.operation_id)
                .await
                .unwrap()
                .is_none()
        );
        let expired = client.expire_wallet_lots(&expiry).await.unwrap();
        assert_eq!(
            client
                .wallet_expiration_receipt(&expiry.operation_id)
                .await
                .unwrap(),
            Some(expired.clone())
        );
        assert_eq!(expired.amount_credits, Credits::from_whole(5));
        assert_eq!(client.expire_wallet_lots(&expiry).await.unwrap(), expired);
    }

    async fn spawn_lago_mock(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Lago listener");
        let addr = listener.local_addr().expect("mock Lago addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("mock Lago server");
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_read_without_valid_json_is_unknown_and_not_empty() {
        use axum::routing::get;
        let app = axum::Router::new()
            .route("/api/v1/broken", get(|| async { "{\"customer_usage\":{" }))
            .route("/api/v1/empty", get(|| async { "" }).post(|| async { "" }))
            .route(
                "/api/v1/short",
                get(|| async {
                    let chunks = [
                        Ok(axum::body::Bytes::from_static(b"{\"customer_usage\":{}}")),
                        Err(std::io::Error::other("connection lost")),
                    ];
                    axum::body::Body::from_stream(futures::stream::iter(chunks))
                }),
            )
            .route("/api/v1/new", get(|| async { "{\"customer_usage\":{}}" }));
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        for path in ["broken", "empty", "short"] {
            let error = client
                .json_request(reqwest::Method::GET, path, None)
                .await
                .expect_err(path);
            assert!(
                matches!(
                    error.kind,
                    LagoErrorKind::Retry | LagoErrorKind::Unavailable
                ),
                "{path}: {error:?}"
            );
        }
        // A customer without usage has an object without an amount, and that is zero.
        let usage = client
            .json_request(reqwest::Method::GET, "new", None)
            .await
            .unwrap();
        assert_eq!(
            super::extract_current_usage_credits(&usage).unwrap(),
            Credits::ZERO
        );
        // The status alone accepts a write, as before.
        let accepted = client
            .json_request(reqwest::Method::POST, "empty", Some(json!({})))
            .await
            .unwrap();
        assert_eq!(accepted, Value::Null);
    }

    fn service_price_sync() -> ServicePriceSync {
        ServicePriceSync {
            metric_code: "platform_svc_llm-openai".to_string(),
            metric_name: "OpenAI platform usage".to_string(),
            metric_description: "NyxID-managed platform usage price".to_string(),
            credits_per_unit: "0.125".to_string(),
        }
    }

    #[tokio::test]
    async fn tax_sweep_overlaps_independent_gets_and_reuses_only_verified_entities() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let customer = barrier.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let app = axum::Router::new()
            .route("/api/v1/customers/{owner}",axum::routing::get(move |axum::extract::Path(owner):axum::extract::Path<String>| {
                let barrier = customer.clone();
                async move {
                    barrier.wait().await;
                    if owner=="slow" {tokio::time::sleep(std::time::Duration::from_millis(80)).await;}
                    axum::Json(json!({"customer":{"external_id":owner,"billing_entity_code":if owner=="c"{"other"}else{"one"},"taxes":[]}}))
                }
            }))
            .route("/api/v1/subscriptions/{sub}",axum::routing::get(move |axum::extract::Path(sub):axum::extract::Path<String>| {
                let barrier = barrier.clone();
                async move {
                    barrier.wait().await;
                    axum::Json(json!({"subscription":{"external_id":sub,"external_customer_id":sub,"plan":{"code":"custom","taxes":[],"charges":[]}}}))
                }
            }))
            .route("/api/v1/billing_entities/{code}",axum::routing::get(move |axum::extract::Path(code):axum::extract::Path<String>| {
                seen.fetch_add(1,Ordering::SeqCst);
                async move {axum::Json(json!({"billing_entity":{"code":code,"taxes":[]}}))}
            }));
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        let mut batch = super::TaxBatch::default();
        for (owner, epoch, expected) in [("a", 1, 1), ("b", 1, 1), ("c", 1, 2), ("b", 2, 3)] {
            batch.prepare(epoch, 900);
            let config = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                client.tax_config_in_batch(owner, owner, &mut batch),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(config.customer["external_id"], owner);
            assert_eq!(calls.load(Ordering::SeqCst), expected);
        }
        assert!(
            client
                .tax_config_in_batch("a", "b", &mut batch)
                .await
                .is_err()
        );
        batch.prepare(2, 900);
        // Still valid at selection, expired by the time the customer arrives.
        batch.entities.get_mut("one").unwrap().0 =
            chrono::Utc::now() - chrono::Duration::milliseconds(19_960);
        client
            .tax_config_in_batch("slow", "slow", &mut batch)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        client.tax_config("a", "a").await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn reservation_entitlements_coalesce_and_require_provider_validation() {
        use axum::response::IntoResponse;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let app = axum::Router::new().route(
            "/api/v1/subscriptions/{sub}/entitlements",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let n = seen.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(
                        headers.contains_key("if-none-match"),
                        matches!(n, 1 | 4 | 6 | 9)
                    );
                    match n {
                        1 => (StatusCode::NOT_MODIFIED, [("etag", "\"v1\"")]).into_response(),
                        4 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        9 => {
                            let mut response =
                                (StatusCode::NOT_MODIFIED, [("etag", "\"v1\"")]).into_response();
                            response
                                .headers_mut()
                                .append("etag", "\"v2\"".parse().unwrap());
                            response
                        }
                        6 => axum::Json(json!({"entitlements":[]})).into_response(),
                        _ => (
                            [("etag", "\"v1\"")],
                            axum::Json(json!({"entitlements":[{"code":"model"}]})),
                        )
                            .into_response(),
                    }
                }
            }),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        let first = || client.admission_entitlements("owner", "sub");
        let (one, two) = tokio::join!(first(), first());
        assert_eq!(one.unwrap(), two.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(first().await.unwrap()[0].code, "model");
        client.admission_entitlements("other", "sub").await.unwrap();
        client
            .admission_entitlements("owner", "other")
            .await
            .unwrap();
        assert!(first().await.is_err());
        assert_eq!(first().await.unwrap()[0].code, "model");
        assert!(first().await.unwrap().is_empty());
        client.entitlements("sub").await.unwrap();
        first().await.unwrap();
        assert!(first().await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 10);
    }

    #[tokio::test]
    async fn late_admissions_wait_for_a_new_entitlement_read() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let gate = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
        let server_gate = gate.clone();
        let app = axum::Router::new().route(
            "/api/v1/subscriptions/sub/entitlements",
            axum::routing::get(move || {
                let gate = server_gate.clone();
                let n = seen.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        gate.0.notify_one();
                        gate.1.notified().await;
                        axum::Json(json!({"entitlements":[{"code":"model"}]}))
                    } else {
                        axum::Json(json!({"entitlements":[]}))
                    }
                }
            }),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        let read = || client.admission_entitlements("owner", "sub");
        let (first, (second, third)) = tokio::join!(read(), async {
            gate.0.notified().await;
            let mut late = Box::pin(async { tokio::join!(read(), read()) });
            assert!(futures::poll!(&mut late).is_pending());
            gate.1.notify_one();
            late.await
        });
        assert_eq!(first.unwrap()[0].code, "model");
        assert!(second.unwrap().is_empty() && third.unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn entitlement_timeout_includes_queue_and_releases_other_callers() {
        use crate::errors::AppError;
        use std::{
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            time::Duration,
        };
        use tokio::sync::Notify;

        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let gate = Arc::new((Notify::new(), Notify::new()));
        let server_gate = gate.clone();
        let app = axum::Router::new().route(
            "/api/v1/subscriptions/sub/entitlements",
            axum::routing::get(move || {
                let gate = server_gate.clone();
                let n = seen.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        gate.0.notify_one();
                        gate.1.notified().await;
                    }
                    axum::Json(json!({"entitlements":[{"code":"model"}]}))
                }
            }),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        let read = || client.admission_entitlements("owner", "sub");
        let half = Duration::from_secs(super::HTTP_TIMEOUT_SECS) / 2;
        let mut first = Box::pin(read());
        tokio::select! {
            _=&mut first=>panic!("first GET did not wait"),
            ()=gate.0.notified()=>{}
        }
        let mut late = Box::pin(read());
        assert!(futures::poll!(&mut late).is_pending());
        // Freeze only between network events to avoid automatic time jumps
        // while the loopback server is waiting for I/O.
        tokio::time::pause();
        tokio::time::advance(half).await;
        tokio::time::resume();
        gate.1.notify_one();
        assert_eq!(first.await.unwrap()[0].code, "model");
        tokio::select! {
            _=&mut late=>panic!("second GET did not wait"),
            ()=gate.0.notified()=>{}
        }
        let mut next = Box::pin(read());
        assert!(futures::poll!(&mut next).is_pending());
        tokio::time::pause();
        tokio::time::advance(half + Duration::from_secs(1)).await;
        tokio::time::resume();
        let expired = tokio::time::timeout(Duration::from_secs(2), late)
            .await
            .expect("queue time must count against the same deadline");
        assert!(matches!(
            expired,
            Err(AppError::BillingProviderUnavailable(_))
        ));
        assert_eq!(next.await.unwrap()[0].code, "model");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        gate.1.notify_one();
    }

    #[tokio::test]
    async fn tax_configuration_reads_custom_subscription_plan_and_customer_billing_entity_exactly()
    {
        let app = axum::Router::new()
            .route("/api/v1/customers/owner", axum::routing::get(|| async {
                axum::Json(json!({"customer":{"external_id":"owner","billing_entity_code":"entity-b","taxes":[{"code":"customer","name":"Customer","rate":"9"}]}}))
            }))
            .route("/api/v1/subscriptions/sub", axum::routing::get(|| async {
                ([(axum::http::header::CONTENT_TYPE,"application/json")], r#"{"subscription":{"external_id":"sub","external_customer_id":"owner","plan":{"code":"custom-plan","taxes":[],"charges":[{"billable_metric_code":"requests","taxes":[{"code":"exact","name":"Exact tax","rate":9.123456789012}]}]}}}"#)
            }))
            .route("/api/v1/billing_entities/entity-b", axum::routing::get(|| async {
                axum::Json(json!({"billing_entity":{"code":"entity-b","taxes":[{"code":"default","name":"Default","rate":"20"}]}}))
            }));
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        let config = client.tax_config("owner", "sub").await.unwrap();
        let profile =
            crate::services::billing::taxes::resolve_config("owner", "sub", &config).unwrap();
        assert_eq!(profile.billing_entity_code, "entity-b");
        assert_eq!(profile.plan_code, "custom-plan");
        assert_eq!(
            crate::services::billing::taxes::snapshot(&profile, "requests")
                .unwrap()
                .rate_percent
                .to_string(),
            "9.123456789012"
        );
        assert_eq!(
            crate::services::billing::taxes::snapshot(&profile, "other")
                .unwrap()
                .rate_percent
                .to_string(),
            "9"
        );
    }

    #[test]
    fn plan_add_update_remove_preserve_provider_tax_assignments_by_omission() {
        let input = service_price_sync();
        let response = json!({"plan": {"name":"Standard", "code":"standard", "interval":"monthly", "amount_cents":0, "amount_currency":"USD", "taxes":[{"code":"plan-gst","rate":9}], "tax_codes":["stale"],
            "charges":[{"lago_id":"existing", "billable_metric_id":"old", "billable_metric_code":"old", "taxes":[{"code":"charge-gst","rate":5}], "tax_codes":["stale"], "charge_model":"standard", "properties":{"amount":"1"}}]}});
        for metric in ["old", "new"] {
            let mut input = input.clone();
            input.metric_code = metric.into();
            let payload =
                super::plan_update_with_standard_charge(&response, metric, &input).unwrap();
            assert!(payload["plan"].get("taxes").is_none());
            assert!(payload["plan"].get("tax_codes").is_none());
            for charge in payload["plan"]["charges"].as_array().unwrap() {
                assert!(charge.get("taxes").is_none());
                assert!(charge.get("tax_codes").is_none());
            }
            assert_eq!(payload["plan"]["charges"][0]["id"], "existing");
        }
        let mut response = response;
        response["plan"]["charges"].as_array_mut().unwrap().push(json!({
            "lago_id":"to-remove", "billable_metric_code":"remove", "taxes":[{"code":"other-tax","rate":2}]
        }));
        let removed = super::plan_update_without_metric_charge(&response, "remove")
            .unwrap()
            .unwrap();
        assert_eq!(removed["plan"]["charges"].as_array().unwrap().len(), 1);
        assert_eq!(removed["plan"]["charges"][0]["id"], "existing");
        assert!(removed["plan"]["charges"][0].get("tax_codes").is_none());
        assert!(removed["plan"].get("tax_codes").is_none());
    }

    #[tokio::test]
    async fn runtime_subscription_reads_live_provider_identity_without_provisioning() {
        let app = axum::Router::new().route(
            "/api/v1/subscriptions/subscription-1",
            axum::routing::get(|| async {
                axum::Json(json!({ "subscription": {
                    "external_id": "subscription-1", "external_customer_id": "owner-1",
                    "plan_code": "nyxid-standard", "status": "active",
                    "lago_id": "provider-internal-id", "unrelated_field": true,
                } }))
            }),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-api-key".into()).unwrap();
        let proof = client.runtime_subscription("subscription-1").await.unwrap();
        assert_eq!(proof.external_id, "subscription-1");
        assert_eq!(proof.external_customer_id, "owner-1");
        assert_eq!(proof.plan_code, "nyxid-standard");
        assert_eq!(proof.status, "active");
    }

    #[tokio::test]
    async fn runtime_subscription_rejects_missing_malformed_and_mismatched_proof() {
        let valid = json!({
            "external_id": "subscription-1", "external_customer_id": "owner-1",
            "plan_code": "nyxid-standard", "status": "active",
        });
        let mut missing_plan = valid.clone();
        missing_plan.as_object_mut().unwrap().remove("plan_code");
        let mut wrong_id = valid.clone();
        wrong_id["external_id"] = json!("another-subscription");
        let mut numeric_customer = valid.clone();
        numeric_customer["external_customer_id"] = json!(1234);
        let mut empty_status = valid.clone();
        empty_status["status"] = json!("");
        for body in [
            Value::Null,
            json!({}),
            missing_plan,
            wrong_id,
            numeric_customer,
            empty_status,
        ] {
            let app = axum::Router::new().route(
                "/api/v1/subscriptions/subscription-1",
                axum::routing::get(move || {
                    let body = body.clone();
                    async move { axum::Json(json!({ "subscription": body })) }
                }),
            );
            let client =
                LagoClient::new(spawn_lago_mock(app).await, "test-api-key".into()).unwrap();
            assert!(client.runtime_subscription("subscription-1").await.is_err());
        }
        let client = LagoClient::new(
            spawn_lago_mock(axum::Router::new()).await,
            "test-api-key".into(),
        )
        .unwrap();
        assert!(client.runtime_subscription("missing").await.is_err());
    }

    #[tokio::test]
    async fn runtime_subscription_preserves_inactive_status_for_admission_to_reject() {
        let app = axum::Router::new().route(
            "/api/v1/subscriptions/subscription-1",
            axum::routing::get(|| async {
                axum::Json(json!({ "subscription": {
                    "external_id": "subscription-1", "external_customer_id": "owner-1",
                    "plan_code": "nyxid-standard", "status": "terminated",
                } }))
            }),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-api-key".into()).unwrap();
        assert_eq!(
            client
                .runtime_subscription("subscription-1")
                .await
                .unwrap()
                .status,
            "terminated"
        );
    }

    fn plan_response(charges: serde_json::Value) -> serde_json::Value {
        json!({
            "plan": {
                "lago_id": "plan-id",
                "created_at": "2026-08-22T00:00:00Z",
                "name": "Standard",
                "code": "standard",
                "interval": "monthly",
                "amount_cents": 2500,
                "amount_currency": "USD",
                "pay_in_advance": false,
                "bill_charges_monthly": true,
                "customers_count": 12,
                "fixed_charges": [{
                    "lago_id": "fixed-charge-id",
                    "add_on_code": "support"
                }],
                "charges": charges,
            }
        })
    }

    #[tokio::test]
    async fn service_price_sync_creates_missing_metric_and_charge() {
        async fn metric_missing() -> axum::http::StatusCode {
            axum::http::StatusCode::NOT_FOUND
        }
        async fn create_metric(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            assert_eq!(body["billable_metric"]["code"], "platform_svc_llm-openai");
            assert_eq!(body["billable_metric"]["aggregation_type"], "sum_agg");
            assert_eq!(body["billable_metric"]["field_name"], "quantity");
            axum::Json(json!({
                "billable_metric": {
                    "lago_id": "metric-1",
                    "aggregation_type": "sum_agg",
                    "field_name": "quantity"
                }
            }))
        }
        async fn update_metric() -> axum::Json<serde_json::Value> {
            axum::Json(json!({ "billable_metric": { "lago_id": "metric-1" } }))
        }
        async fn get_plan(
            axum::extract::State(saved): axum::extract::State<
                std::sync::Arc<std::sync::Mutex<Option<Value>>>,
            >,
        ) -> axum::Json<serde_json::Value> {
            if let Some(value) = saved.lock().unwrap().clone() {
                return axum::Json(value);
            }
            axum::Json(plan_response(json!([{
                "lago_id": "legacy-charge-id",
                "lago_billable_metric_id": "legacy-metric-id",
                "billable_metric_code": "platform_tokens",
                "charge_model": "standard",
                "invoiceable": true,
                "properties": { "amount": "0.000005" },
                "filters": [{ "key": "model", "values": ["gpt-5"] }]
            }])))
        }
        async fn update_plan(
            axum::extract::State(saved): axum::extract::State<
                std::sync::Arc<std::sync::Mutex<Option<Value>>>,
            >,
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let plan = &body["plan"];
            assert_eq!(plan["name"], "Standard");
            assert_eq!(plan["code"], "standard");
            assert_eq!(plan["interval"], "monthly");
            assert_eq!(plan["amount_cents"], 2500);
            assert_eq!(plan["amount_currency"], "USD");
            assert_eq!(plan["bill_charges_monthly"], true);
            assert!(plan.get("lago_id").is_none());
            assert!(plan.get("created_at").is_none());
            assert!(plan.get("customers_count").is_none());
            assert!(plan.get("fixed_charges").is_none());
            let charges = plan["charges"].as_array().expect("charges array");
            assert_eq!(charges.len(), 2);
            assert_eq!(charges[0]["id"], "legacy-charge-id");
            assert_eq!(charges[0]["lago_billable_metric_id"], "legacy-metric-id");
            assert_eq!(charges[0]["billable_metric_code"], "platform_tokens");
            assert_eq!(charges[0]["properties"]["amount"], "0.000005");
            assert_eq!(charges[0]["filters"][0]["values"][0], "gpt-5");
            assert!(charges[1].get("id").is_none());
            assert_eq!(charges[1]["billable_metric_id"], "metric-1");
            assert_eq!(charges[1]["charge_model"], "standard");
            assert_eq!(charges[1]["properties"]["amount"], "0.000000250001");
            let mut response = plan_response(Value::Array(charges.clone()));
            for charge in response["plan"]["charges"].as_array_mut().unwrap() {
                if charge["billable_metric_id"] == "metric-1" {
                    charge["billable_metric_code"] = json!("platform_svc_llm-openai");
                }
            }
            *saved.lock().unwrap() = Some(response.clone());
            axum::Json(response)
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/billable_metrics/platform_svc_llm-openai",
                    axum::routing::get(metric_missing).put(update_metric),
                )
                .route(
                    "/api/v1/billable_metrics",
                    axum::routing::post(create_metric),
                )
                .route(
                    "/api/v1/plans/standard",
                    axum::routing::get(get_plan).put(update_plan),
                )
                .with_state(std::sync::Arc::new(std::sync::Mutex::new(None::<Value>))),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let price = ServicePriceSync {
            credits_per_unit: "0.000000250001".into(),
            ..service_price_sync()
        };
        client
            .sync_standard_charge("standard", &price)
            .await
            .expect("sync service price");
    }

    #[tokio::test]
    async fn service_price_sync_updates_existing_metric_and_charge() {
        async fn get_metric() -> axum::Json<serde_json::Value> {
            axum::Json(json!({
                "billable_metric": {
                    "lago_id": "metric-1",
                    "aggregation_type": "sum_agg",
                    "field_name": "quantity"
                }
            }))
        }
        async fn update_metric(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            assert_eq!(body["billable_metric"]["name"], "OpenAI platform usage");
            axum::Json(json!({ "billable_metric": { "lago_id": "metric-1" } }))
        }
        async fn get_plan(
            axum::extract::State(saved): axum::extract::State<
                std::sync::Arc<std::sync::Mutex<Option<Value>>>,
            >,
        ) -> axum::Json<serde_json::Value> {
            if let Some(value) = saved.lock().unwrap().clone() {
                return axum::Json(value);
            }
            axum::Json(plan_response(json!([
                {
                    "id": "unrelated-charge-id",
                    "lago_billable_metric_id": "unrelated-metric-id",
                    "billable_metric_code": "platform_requests",
                    "charge_model": "standard",
                    "properties": { "amount": "0.01" }
                },
                {
                    "lago_id": "existing-charge-id",
                    "lago_billable_metric_id": "metric-1",
                    "billable_metric_code": "platform_svc_llm-openai",
                    "charge_model": "standard",
                    "properties": { "amount": "0.25" },
                    "invoiceable": false
                }
            ])))
        }
        async fn update_plan(
            axum::extract::State(saved): axum::extract::State<
                std::sync::Arc<std::sync::Mutex<Option<Value>>>,
            >,
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let plan = &body["plan"];
            assert_eq!(plan["name"], "Standard");
            assert_eq!(plan["amount_currency"], "USD");
            let charges = plan["charges"].as_array().expect("charges array");
            assert_eq!(charges.len(), 2);
            assert_eq!(charges[0]["id"], "unrelated-charge-id");
            assert_eq!(charges[0]["properties"]["amount"], "0.01");
            assert_eq!(charges[1]["id"], "existing-charge-id");
            assert_eq!(charges[1]["properties"]["amount"], "0.125");
            assert_eq!(charges[1]["invoiceable"], true);
            let mut response = plan_response(Value::Array(charges.clone()));
            for charge in response["plan"]["charges"].as_array_mut().unwrap() {
                if charge["billable_metric_id"] == "metric-1" {
                    charge["billable_metric_code"] = json!("platform_svc_llm-openai");
                }
            }
            *saved.lock().unwrap() = Some(response.clone());
            axum::Json(response)
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/billable_metrics/platform_svc_llm-openai",
                    axum::routing::get(get_metric).put(update_metric),
                )
                .route(
                    "/api/v1/plans/standard",
                    axum::routing::get(get_plan).put(update_plan),
                )
                .with_state(std::sync::Arc::new(std::sync::Mutex::new(None::<Value>))),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        client
            .sync_standard_charge("standard", &service_price_sync())
            .await
            .expect("sync service price");
    }

    #[tokio::test]
    async fn service_price_removal_preserves_unrelated_plan_charges() {
        async fn get_plan(
            axum::extract::State(saved): axum::extract::State<
                std::sync::Arc<std::sync::Mutex<Option<Value>>>,
            >,
        ) -> axum::Json<serde_json::Value> {
            if let Some(value) = saved.lock().unwrap().clone() {
                return axum::Json(value);
            }
            axum::Json(plan_response(json!([
                {
                    "lago_id": "legacy-charge-id",
                    "billable_metric_code": "platform_tokens",
                    "charge_model": "standard",
                    "properties": { "amount": "0.000005" }
                },
                {
                    "lago_id": "owned-charge-id",
                    "billable_metric_code": "platform_svc_llm-openai",
                    "charge_model": "standard",
                    "properties": { "amount": "0.125" }
                }
            ])))
        }
        async fn update_plan(
            axum::extract::State(saved): axum::extract::State<
                std::sync::Arc<std::sync::Mutex<Option<Value>>>,
            >,
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let plan = &body["plan"];
            assert_eq!(plan["name"], "Standard");
            assert_eq!(plan["interval"], "monthly");
            let charges = plan["charges"].as_array().expect("charges array");
            assert_eq!(charges.len(), 1);
            assert_eq!(charges[0]["id"], "legacy-charge-id");
            assert_eq!(charges[0]["billable_metric_code"], "platform_tokens");
            let mut response = plan_response(Value::Array(charges.clone()));
            for charge in response["plan"]["charges"].as_array_mut().unwrap() {
                if charge["billable_metric_id"] == "metric-1" {
                    charge["billable_metric_code"] = json!("platform_svc_llm-openai");
                }
            }
            *saved.lock().unwrap() = Some(response.clone());
            axum::Json(response)
        }
        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/plans/standard",
                    axum::routing::get(get_plan).put(update_plan),
                )
                .with_state(std::sync::Arc::new(std::sync::Mutex::new(None::<Value>))),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        client
            .remove_standard_charge("standard", "platform_svc_llm-openai")
            .await
            .expect("remove service price");
    }

    #[tokio::test]
    async fn service_price_sync_rejects_incompatible_existing_metric() {
        async fn get_metric() -> axum::Json<serde_json::Value> {
            axum::Json(json!({
                "billable_metric": {
                    "lago_id": "metric-1",
                    "aggregation_type": "count_agg",
                    "field_name": null
                }
            }))
        }
        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/billable_metrics/platform_svc_llm-openai",
            axum::routing::get(get_metric),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let error = client
            .sync_standard_charge("standard", &service_price_sync())
            .await
            .expect_err("incompatible metric must fail");

        assert!(error.to_string().contains("incompatible aggregation"));
    }

    #[test]
    fn every_raw_attempt_requires_single_event_transaction_evidence() {
        use crate::services::billing::sandbox_usage::delivery::{Failure, failure};
        for (details, expected) in [
            (
                json!({"transaction_id":["value_already_exist"]}),
                Failure::Duplicate,
            ),
            (
                json!({"external_id":["value_already_exist"]}),
                Failure::Refused("duplicate_unconfirmed"),
            ),
            (
                json!({"0":{"transaction_id":["value_already_exist"]}}),
                Failure::Refused("duplicate_unconfirmed"),
            ),
        ] {
            let body = json!({"code":"validation_errors","error_details":details});
            let error =
                LagoError::from_response(StatusCode::UNPROCESSABLE_ENTITY, body, String::new());
            assert_eq!(error.kind, LagoErrorKind::Duplicate);
            assert_eq!(failure(&error), expected);
        }
        let body =
            json!({"code":"validation_errors","error_details":{"timestamp":["closed_period"]}});
        let error = LagoError::from_response(StatusCode::UNPROCESSABLE_ENTITY, body, String::new());
        assert_eq!(failure(&error), Failure::Refused("closed_period"));
    }

    #[test]
    fn raw_http_evidence_survives_changes_to_ordinary_retry_policy() {
        use crate::services::billing::sandbox_usage::delivery::{Failure, failure};
        for status in [401, 403, 408, 429, 500, 503] {
            let mut error = LagoError::from_response(
                StatusCode::from_u16(status).unwrap(),
                json!({}),
                String::new(),
            );
            for kind in [LagoErrorKind::DeadLetter, LagoErrorKind::Retry] {
                error.kind = kind;
                let expected = if matches!(status, 401 | 403 | 429) {
                    Failure::Refused("provider_refused")
                } else {
                    Failure::Unanswered
                };
                assert_eq!(failure(&error), expected);
            }
        }
    }

    #[test]
    fn duplicate_transaction_is_success_class() {
        let body = json!({
            "status": 422,
            "code": "validation_errors",
            "error_details": {
                "0": { "transaction_id": ["value_already_exist"] }
            }
        });

        assert_eq!(
            classify_lago_failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                Some("validation_errors"),
                &body
            ),
            LagoErrorKind::Duplicate
        );
    }

    #[tokio::test]
    async fn payment_url_retries_until_lago_attaches_the_invoice() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/wallet_transactions/txn-race/payment_url",
            axum::routing::post(move || {
                let calls = handler_calls.clone();
                async move {
                    if calls.fetch_add(1, AtomicOrdering::SeqCst) < 2 {
                        (
                            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                            axum::Json(json!({
                                "status": 422,
                                "error": "Unprocessable Entity",
                                "code": "validation_errors",
                                "error_details": {
                                    "base": ["wallet_transaction_has_no_attached_invoice"]
                                }
                            })),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            axum::Json(json!({
                                "wallet_transaction_payment_details": {
                                    "payment_url": "https://pay.example/ready",
                                    "payment_provider": "stripe"
                                }
                            })),
                        )
                    }
                }
            }),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let details = client
            .generate_wallet_transaction_payment_url("txn-race")
            .await
            .expect("payment url after retries");

        assert_eq!(details.payment_url, "https://pay.example/ready");
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 3);
    }

    #[tokio::test]
    async fn payment_url_does_not_retry_other_validation_errors() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/wallet_transactions/txn-bad/payment_url",
            axum::routing::post(move || {
                let calls = handler_calls.clone();
                async move {
                    calls.fetch_add(1, AtomicOrdering::SeqCst);
                    (
                        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                        axum::Json(json!({
                            "status": 422,
                            "error": "Unprocessable Entity",
                            "code": "validation_errors",
                            "error_details": { "base": ["no_linked_payment_provider"] }
                        })),
                    )
                }
            }),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let error = client
            .generate_wallet_transaction_payment_url("txn-bad")
            .await
            .expect_err("non-race validation errors fail fast");

        assert!(error.to_string().contains("no_linked_payment_provider"));
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
    }

    #[tokio::test]
    async fn credit_invoices_parse_payment_outcomes_and_customer() {
        async fn list_invoices(
            axum::extract::Query(query): axum::extract::Query<
                std::collections::HashMap<String, String>,
            >,
        ) -> axum::Json<serde_json::Value> {
            assert_eq!(
                query.get("external_customer_id").map(String::as_str),
                Some("owner-1")
            );
            assert_eq!(
                query.get("invoice_type").map(String::as_str),
                Some("credit")
            );
            axum::Json(json!({
                "invoices": [
                    {
                        "lago_id": "inv-paid",
                        "number": "CHR-001-001",
                        "total_amount_cents": 100,
                        "status": "finalized",
                        "payment_status": "succeeded",
                        "issuing_date": "2026-07-29",
                        "customer": { "external_id": "owner-1" }
                    },
                    {
                        "lago_id": "inv-open",
                        "number": "CHR-001-002",
                        "total_amount_cents": 10000,
                        "status": "finalized",
                        "payment_status": "pending",
                        "customer": { "external_id": "owner-1" }
                    }
                ]
            }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new().route("/api/v1/invoices", axum::routing::get(list_invoices)),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let invoices = client.credit_invoices("owner-1").await.expect("invoices");

        assert_eq!(invoices.len(), 2);
        assert_eq!(invoices[0].lago_id, "inv-paid");
        assert_eq!(invoices[0].payment_status, "succeeded");
        assert_eq!(invoices[0].external_customer_id.as_deref(), Some("owner-1"));
        assert_eq!(invoices[1].total_amount_cents, 10000);
    }

    #[tokio::test]
    async fn invoice_download_retries_until_the_pdf_exists() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/invoices/inv-1/download",
            axum::routing::post(move || {
                let calls = counter.clone();
                async move {
                    let file_url = if calls.fetch_add(1, AtomicOrdering::SeqCst) < 1 {
                        serde_json::Value::Null
                    } else {
                        json!("https://lago.example/receipt.pdf")
                    };
                    axum::Json(json!({
                        "invoice": { "lago_id": "inv-1", "file_url": file_url }
                    }))
                }
            }),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let url = client
            .invoice_download_url("inv-1")
            .await
            .expect("download url");

        assert_eq!(url.as_deref(), Some("https://lago.example/receipt.pdf"));
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    }

    #[test]
    fn only_exact_settled_and_consumed_credits_prove_a_wallet_pair() {
        let mut body = json!({"wallets":[{"status":"terminated"},{"status":"active","lago_id":"w",
            "external_customer_id":"c","credits_balance":"1.000000000001",
            "consumed_credits":2,"credits_ongoing_balance":"9"}]});
        let pair = super::parse_wallet_reading(&body, "c", Some("w"))
            .unwrap()
            .pair
            .unwrap();
        assert_eq!(pair.wallet_id, "w");
        assert_eq!(pair.settled.pico(), 1_000_000_000_001);
        assert_eq!(pair.consumed, Credits::from_whole(2));
        assert!(super::parse_wallet_reading(&body, "another", None).is_none());
        assert!(super::parse_wallet_reading(&body, "c", Some("other")).is_none());
        for key in [
            "status",
            "lago_id",
            "external_customer_id",
            "credits_balance",
        ] {
            let value = body["wallets"][1]
                .as_object_mut()
                .unwrap()
                .remove(key)
                .unwrap();
            assert!(
                super::parse_wallet_reading(&body, "c", None).is_none(),
                "{key}"
            );
            body["wallets"][1][key] = value;
        }
        body["wallets"][1]["consumed_credits"] = serde_json::Value::Null;
        let unpaired = super::parse_wallet_reading(&body, "c", Some("w")).unwrap();
        assert!(unpaired.pair.is_none());
        assert_eq!(unpaired.balance, pair.settled);
        body["wallets"][1]["status"] = json!("pending");
        assert!(super::parse_wallet_reading(&body, "c", Some("w")).is_none());
    }

    #[test]
    fn decimal_credits_parse_to_micros_without_float_drift() {
        assert_eq!(decimal_credits("0.000005"), Some(Credits::from_micros(5)));
        assert_eq!(decimal_credits("0.01"), Some(Credits::from_micros(10_000)));
        assert_eq!(decimal_credits("1"), Some(Credits::from_micros(1_000_000)));
        assert_eq!(
            decimal_credits("2.5"),
            Some(Credits::from_micros(2_500_000))
        );
        assert_eq!(
            decimal_credits(" 0.25 "),
            Some(Credits::from_micros(250_000))
        );
        // Issue #1672: preserve the sub-micro fraction previously truncated here.
        assert_eq!(
            decimal_credits("0.0000019"),
            Some(Credits::from_pico(1_900_000).unwrap())
        );
        assert_eq!(decimal_credits("-1"), None);
        assert_eq!(decimal_credits("abc"), None);
        assert_eq!(decimal_credits("1.2x"), None);
        assert_eq!(decimal_credits("1.123456x"), None);
        assert_eq!(decimal_credits(""), None);
        assert_eq!(
            decimal_credits("1000000001.25"),
            Some(Credits::from_micros(1_000_000_001_250_000))
        );
    }

    #[tokio::test]
    async fn plan_rates_parse_standard_charges_and_skip_others() {
        async fn get_plan() -> axum::Json<serde_json::Value> {
            axum::Json(json!({
                "plan": {
                    "code": "starter",
                    "charges": [
                        {
                            "billable_metric_code": "platform_tokens",
                            "charge_model": "standard",
                            "properties": { "amount": "0.000005" }
                        },
                        {
                            "billable_metric_code": "platform_requests",
                            "charge_model": "standard",
                            "properties": { "amount": "0.01" }
                        },
                        {
                            "billable_metric_code": "platform_svc_image_byok_cache_read_tokens",
                            "charge_model": "standard",
                            "properties": { "amount": "0.000000250001" },
                        },
                        {
                            "billable_metric_code": "resale_tokens",
                            "charge_model": "graduated",
                            "properties": {}
                        }
                    ]
                }
            }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new().route("/api/v1/plans/starter", axum::routing::get(get_plan)),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let rates = client.plan_rates("starter").await.expect("plan rates");

        assert_eq!(
            rates.rates,
            vec![
                PlanRate {
                    lago_metric_code: "platform_tokens".to_string(),
                    credits_per_unit_micros: 5,
                    credits_per_unit_pico: Some(5_000_000),
                },
                PlanRate {
                    lago_metric_code: "platform_requests".to_string(),
                    credits_per_unit_micros: 10_000,
                    credits_per_unit_pico: Some(10_000_000_000),
                },
                PlanRate {
                    lago_metric_code: "platform_svc_image_byok_cache_read_tokens".into(),
                    credits_per_unit_micros: 0,
                    credits_per_unit_pico: Some(250001)
                },
            ]
        );
    }

    #[test]
    fn validation_error_without_duplicate_indicator_is_not_conflict_like() {
        let body = json!({
            "status": 422,
            "error": "Unprocessable Entity",
            "code": "validation_errors",
            "error_details": { "rate_amount": ["is not a number"] }
        });
        let error = LagoError::from_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            body.clone(),
            body.to_string(),
        );

        assert!(!error.is_conflict_like());
    }

    #[test]
    fn validation_error_with_duplicate_indicator_is_conflict_like() {
        let body = json!({
            "status": 422,
            "error": "Unprocessable Entity",
            "code": "validation_errors",
            "error_details": { "external_id": ["value_already_exist"] }
        });
        let error = LagoError::from_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            body.clone(),
            body.to_string(),
        );

        assert!(error.is_conflict_like());
    }

    #[test]
    fn extract_active_wallet_skips_terminated_wallets() {
        let body = json!({
            "wallets": [
                { "lago_id": "w-terminated", "status": "terminated", "credits_balance": "5.0" },
                { "lago_id": "w-active", "status": "active", "credits_balance": "3.0" }
            ]
        });

        let wallet = extract_active_wallet(&body).expect("active wallet");
        assert_eq!(wallet.id, "w-active");

        let all_terminated = json!({
            "wallets": [
                { "lago_id": "w-terminated", "status": "terminated", "credits_balance": "5.0" }
            ]
        });
        assert!(extract_active_wallet(&all_terminated).is_none());
    }

    #[test]
    fn missing_billable_metric_is_dead_letter_class() {
        let body = json!({ "code": "billable_metric_not_found" });

        assert_eq!(
            classify_lago_failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                Some("billable_metric_not_found"),
                &body
            ),
            LagoErrorKind::DeadLetter
        );
    }

    #[test]
    fn rate_limit_and_server_errors_retry() {
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert_eq!(
                classify_lago_failure(status, None, &json!({})),
                LagoErrorKind::Retry,
                "{status}"
            );
        }
        assert_eq!(
            classify_lago_failure(StatusCode::BAD_GATEWAY, None, &json!({})),
            LagoErrorKind::Retry
        );
    }

    #[tokio::test]
    async fn rate_refresh_rejects_excess_precision_and_out_of_range_rates() {
        for price in ["0.0000000000001", "1000000.000000000001", "-0.1"] {
            let app = axum::Router::new().route(
                "/api/v1/plans/plan",
                axum::routing::get(move || async move {
                    axum::Json(json!({
                        "plan": {
                            "charges": [
                                {
                                    "billable_metric_code": "metric",
                                    "charge_model": "standard",
                                    "properties": { "amount": price },
                                },
                                {
                                    "billable_metric_code": "good",
                                    "charge_model": "standard",
                                    "properties": { "amount": "0.125" },
                                },
                            ]
                        }
                    }))
                }),
            );
            let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
            // An invalid metric must fail closed without disabling good metrics.
            let rates = client.plan_rates("plan").await.unwrap();
            assert_eq!(rates.rates.len(), 1);
            assert_eq!(rates.rates[0].lago_metric_code, "good");
            assert_eq!(rates.rates[0].credits_per_unit_pico, Some(125_000_000_000));
            assert_eq!(rates.rejected, vec!["metric"]);
        }
        let app = axum::Router::new().route(
            "/api/v1/plans/plan",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    r#"{
                "plan": {
                    "charges": [{
                        "billable_metric_code": "metric",
                        "charge_model": "standard",
                        "properties": { "amount": 8e-7 }
                    }]
                }
            }"#,
                )
            }),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        assert_eq!(
            client.plan_rates("plan").await.unwrap().rates[0].credits_per_unit_pico,
            Some(800_000)
        );
    }

    #[test]
    fn external_boundaries_reject_loss_and_parse_numeric_json_exactly() {
        // The old void path silently truncated 1.234567 to 1.23456.
        assert!(super::credits_to_lago_void_amount(Credits::from_micros(1_234_567)).is_err());
        assert_eq!(
            super::credits_to_lago_void_amount(Credits::from_micros(1_234_560)).unwrap(),
            "1.23456"
        );
        let value: Value =
            super::parse_lago_json(r#"{"wallet":{"credits_balance":9007199254740993.12345}}"#)
                .unwrap();
        assert_eq!(
            extract_wallet_balance_credits(&value).unwrap().to_string(),
            "9007199254740993.12345"
        );
        assert_eq!(
            super::extract_current_usage_credits(&json!({"amount_cents":"0.00008"}))
                .unwrap()
                .to_string(),
            "0.0000008"
        );
        assert!(super::extract_current_usage_credits(&json!({"amount_cents":"invalid"})).is_err());
        // Exact provider parsing must not alter JSON-to-BSON serialization
        // elsewhere in the application.
        assert_eq!(bson::to_bson(&json!(0.6)).unwrap(), bson::Bson::Double(0.6));
    }

    #[test]
    fn wallet_balance_extracts_common_lago_shapes() {
        assert_eq!(
            extract_wallet_balance_credits(&json!({
                "wallet": { "credits_balance": "42.4" }
            })),
            // Issue #1672: fractional provider balances must not round to whole credits.
            Some("42.4".parse().unwrap())
        );
        assert_eq!(
            extract_wallet_balance_credits(&json!({
                "wallets": [{ "credits_ongoing_balance": "12.0" }]
            })),
            Some(crate::models::credits::Credits::from_whole(12))
        );
        assert_eq!(
            extract_wallet_balance_credits(&json!({
                "wallets": [{
                    "credits_balance": "9.0",
                    "credits_ongoing_balance": "99.0"
                }]
            })),
            Some(crate::models::credits::Credits::from_whole(9)),
            "OSS settled balance must win over stale premium ongoing balance"
        );
    }

    #[tokio::test]
    async fn provisioning_r2_client_dispatch_outcomes_are_typed() {
        use super::ProviderDispatch;
        for (status, body, expected) in [
            (400, json!({}), "refused"),
            (401, json!({}), "refused"),
            (403, json!({}), "refused"),
            (404, json!({}), "refused"),
            (408, json!({}), "refused"),
            (409, json!({}), "exists"),
            (
                422,
                json!({"code":"validation_errors","error_details":{"code":["value_already_exist"]}}),
                "exists",
            ),
            (
                422,
                json!({"code":"validation_errors","error_details":{"name":["value_is_mandatory"]}}),
                "refused",
            ),
            (429, json!({}), "refused"),
            (500, json!({}), "ambiguous"),
            (503, json!({}), "ambiguous"),
            (200, json!({}), "ambiguous"),
        ] {
            let app = axum::Router::new()
                .route(
                    "/api/v1/wallets",
                    axum::routing::get(|| async { axum::Json(json!({"wallets":[]})) }).post(
                        move || {
                            let body = body.clone();
                            async move {
                                (
                                    axum::http::StatusCode::from_u16(status).unwrap(),
                                    axum::Json(body),
                                )
                            }
                        },
                    ),
                )
                .route(
                    "/api/v1/wallet_transactions",
                    axum::routing::post(move || async move {
                        (
                            axum::http::StatusCode::from_u16(status).unwrap(),
                            axum::Json(json!({})),
                        )
                    }),
                );
            let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
            fn outcome<T>(outcome: ProviderDispatch<T>) -> &'static str {
                match outcome {
                    ProviderDispatch::Applied(_) => "applied",
                    ProviderDispatch::AlreadyExists(_) => "exists",
                    ProviderDispatch::Refused(_) => "refused",
                    ProviderDispatch::Ambiguous(_) => "ambiguous",
                }
            }
            assert_eq!(
                outcome(
                    client
                        .dispatch_wallet_create("owner", &super::DispatchWindow::capture())
                        .await
                ),
                expected,
                "wallet status {status}"
            );
            let void_expected = if status == 422 { "refused" } else { expected };
            assert_eq!(
                outcome(
                    client
                        .dispatch_wallet_void(
                            "wallet",
                            Credits::from_whole(3),
                            "op",
                            &super::DispatchWindow::capture()
                        )
                        .await
                ),
                void_expected,
                "void status {status}"
            );
        }
    }

    #[tokio::test]
    async fn provisioning_2468_wallet_create_sends_a_stable_provider_code() {
        use std::sync::{Arc, Mutex};
        let body = Arc::new(Mutex::new(serde_json::Value::Null));
        let recorded = body.clone();
        let app = axum::Router::new().route(
            "/api/v1/wallets",
            axum::routing::get(|| async { axum::Json(json!({"wallets":[]})) }).post(
                move |axum::Json(value): axum::Json<serde_json::Value>| {
                    let body = recorded.clone();
                    async move {
                        *body.lock().unwrap() = value;
                        axum::Json(json!({"wallet":{"lago_id":"canonical","credits_balance":"0"}}))
                    }
                },
            ),
        );
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        client.ensure_wallet("owner").await.unwrap();
        assert_eq!(body.lock().unwrap()["wallet"]["code"], "nyxid");
    }

    #[tokio::test]
    async fn provisioning_2468_wallet_create_has_stable_code_and_reads_back_ambiguous_result() {
        use std::sync::{Arc, Mutex};
        let calls = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let get_calls = calls.clone();
        let post_calls = calls.clone();
        let app = axum::Router::new().route("/api/v1/wallets",
            axum::routing::get(move || {
                let calls = get_calls.clone();
                async move {
                    let wallets = if calls.lock().unwrap().is_empty() { vec![] } else {
                        vec![json!({"lago_id":"canonical", "status":"active", "credits_balance":"0"})]
                    };
                    axum::Json(json!({"wallets":wallets}))
                }
            }).post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let calls = post_calls.clone();
                async move {
                    calls.lock().unwrap().push(body);
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                }
            }));
        let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
        let result = client.ensure_wallet("owner").await;
        assert!(
            result.is_ok(),
            "accepted ambiguous create must be read back: {result:?}"
        );
        assert_eq!(result.unwrap().id, "canonical");
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(calls.lock().unwrap()[0]["wallet"]["code"], "nyxid");
    }

    #[tokio::test]
    async fn provisioning_2468_deterministic_creates_read_back_ambiguous_responses() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        for resource in ["customers", "subscriptions"] {
            let accepted = Arc::new(AtomicBool::new(false));
            let creates = Arc::new(AtomicUsize::new(0));
            let for_get = accepted.clone();
            let for_post = accepted.clone();
            let for_count = creates.clone();
            let wrapper = if resource == "customers" {
                "customer"
            } else {
                "subscription"
            };
            let external_id = if resource == "customers" {
                "owner"
            } else {
                "owner:starter"
            };
            let app = axum::Router::new()
                .route(
                    &format!("/api/v1/{resource}/{{external_id}}"),
                    axum::routing::get(
                        move |axum::extract::Path(id): axum::extract::Path<String>| {
                            let accepted = for_get.clone();
                            async move {
                                assert_eq!(id, external_id);
                                if accepted.load(Ordering::SeqCst) {
                                    (
                                        axum::http::StatusCode::OK,
                                        axum::Json(json!({(wrapper):{"external_id":external_id}})),
                                    )
                                } else {
                                    (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({})))
                                }
                            }
                        },
                    ),
                )
                .route(
                    &format!("/api/v1/{resource}"),
                    axum::routing::post(move || {
                        let accepted = for_post.clone();
                        let creates = for_count.clone();
                        async move {
                            creates.fetch_add(1, Ordering::SeqCst);
                            accepted.store(true, Ordering::SeqCst);
                            axum::http::StatusCode::SERVICE_UNAVAILABLE
                        }
                    }),
                );
            let client = LagoClient::new(spawn_lago_mock(app).await, "test-key".into()).unwrap();
            let result = if resource == "customers" {
                client
                    .ensure_customer(&OwnerProvisionInput {
                        external_customer_id: "owner".into(),
                        name: None,
                        email: None,
                    })
                    .await
            } else {
                client.ensure_subscription("owner", "starter").await
            };
            assert!(
                result.is_ok(),
                "{resource} ambiguous response needs readback: {result:?}"
            );
            assert_eq!(result.unwrap(), external_id);
            assert_eq!(creates.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn ensure_customer_gets_existing_customer_before_create() {
        async fn get_customer() -> axum::Json<serde_json::Value> {
            axum::Json(json!({
                "customer": {
                    "external_id": "owner-1", "timezone": null, "applicable_timezone": "UTC"
                }
            }))
        }

        async fn create_customer() -> axum::http::StatusCode {
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/customers/owner-1",
                    axum::routing::get(get_customer),
                )
                .route("/api/v1/customers", axum::routing::post(create_customer)),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let customer_id = client
            .ensure_customer(&OwnerProvisionInput {
                external_customer_id: "owner-1".to_string(),
                name: Some("Owner One".to_string()),
                email: None,
            })
            .await
            .expect("ensure customer");

        assert_eq!(customer_id, "owner-1");
    }

    #[tokio::test]
    async fn ensure_customer_links_payment_provider_when_configured() {
        async fn get_customer() -> axum::http::StatusCode {
            axum::http::StatusCode::NOT_FOUND
        }

        async fn create_customer(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let billing = &body["customer"]["billing_configuration"];
            assert_eq!(billing["payment_provider"].as_str(), Some("stripe"));
            assert_eq!(billing["payment_provider_code"].as_str(), Some("sandbox"));
            assert_eq!(billing["sync_with_provider"].as_bool(), Some(true));
            axum::Json(json!({ "customer": {
                "external_id": "owner-1", "timezone": null, "applicable_timezone": "UTC"
            } }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/customers/owner-1",
                    axum::routing::get(get_customer),
                )
                .route("/api/v1/customers", axum::routing::post(create_customer)),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string())
            .expect("client")
            .with_payment_provider_code(Some("sandbox".to_string()));

        let customer_id = client
            .ensure_customer(&OwnerProvisionInput {
                external_customer_id: "owner-1".to_string(),
                name: Some("Owner One".to_string()),
                email: None,
            })
            .await
            .expect("ensure customer");

        assert_eq!(customer_id, "owner-1");
    }

    #[tokio::test]
    async fn wallet_balance_reads_by_external_customer_id() {
        async fn get_wallet(
            axum::extract::Query(query): axum::extract::Query<
                std::collections::HashMap<String, String>,
            >,
        ) -> axum::Json<serde_json::Value> {
            assert_eq!(
                query.get("external_customer_id").map(String::as_str),
                Some("owner-1")
            );
            axum::Json(json!({
                "wallets": [{ "credits_balance": "77" }]
            }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new().route("/api/v1/wallets", axum::routing::get(get_wallet)),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let balance = client
            .wallet_balance("owner-1")
            .await
            .expect("wallet balance");

        assert_eq!(balance, 77);
    }

    #[tokio::test]
    async fn wallet_reading_preserves_ordinary_balances_without_confirmation_evidence() {
        for (wallet, mismatch) in [
            (
                json!({"status":"active","external_customer_id":"owner-1","lago_id":"other",
                   "credits_balance":"12.75","consumed_credits":"2"}),
                true,
            ),
            (
                json!({"status":"active","external_customer_id":"other","lago_id":"expected",
                   "credits_balance":"12.75"}),
                true,
            ),
            (
                json!({"status":"active","external_customer_id":"owner-1","lago_id":"expected",
                   "credits_ongoing_balance":"12.75","consumed_credits":"2"}),
                false,
            ),
            (json!({"credits_balance":"12.75"}), false),
            (
                json!({"status":"active","external_customer_id":"owner-1","lago_id":"expected",
                   "credits_balance":"12.75"}),
                false,
            ),
        ] {
            let app = axum::Router::new().route(
                "/api/v1/wallets",
                axum::routing::get(move || async move {
                    axum::Json(json!({"wallets":[
                        {"status":"terminated","credits_balance":"99"}, wallet
                    ]}))
                }),
            );
            let client =
                LagoClient::new(spawn_lago_mock(app).await, "test-key".to_string()).unwrap();
            let reading = client
                .wallet_reading("owner-1", Some("expected"))
                .await
                .unwrap();
            assert_eq!(reading.balance, Credits::from_micros(12_750_000));
            assert_eq!(reading.binding_mismatch, mismatch);
            assert!(reading.pair.is_none());
        }
    }

    #[tokio::test]
    async fn create_wallet_topup_does_not_grant_free_credits() {
        async fn create_topup(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let wt = &body["wallet_transaction"];
            // Bug #1050: granted_credits are FREE/promotional in Lago, so a paid
            // top-up must grant ONLY the paid amount — granted_credits MUST be 0,
            // otherwise the customer receives 2N credits for an N payment.
            // Amounts are decimal strings: Lago rejects JSON numbers.
            assert_eq!(wt["paid_credits"].as_str(), Some("500"), "paid_credits");
            assert_eq!(
                wt["granted_credits"].as_str(),
                Some("0"),
                "granted_credits must be 0 for a paid top-up"
            );
            assert_eq!(
                wt["invoice_requires_successful_payment"].as_bool(),
                Some(true),
                "paid top-up must require successful payment before settlement"
            );
            axum::Json(json!({
                "wallet_transaction": {
                    "id": "txn-1",
                    "lago_invoice_id": "invoice-1"
                }
            }))
        }

        async fn generate_payment_url() -> axum::Json<serde_json::Value> {
            axum::Json(json!({
                "wallet_transaction_payment_details": {
                    "payment_url": "https://pay.example/checkout",
                    "payment_provider": "stripe"
                }
            }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/wallet_transactions",
                    axum::routing::post(create_topup),
                )
                .route(
                    "/api/v1/wallet_transactions/txn-1/payment_url",
                    axum::routing::post(generate_payment_url),
                )
                .route(
                    "/api/v1/invoices/invoice-1",
                    axum::routing::get(|| async {
                        axum::Json(json!({
                            "invoice": { "lago_id": "invoice-1", "status": "finalized" }
                        }))
                    }),
                ),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let checkout = client
            .create_wallet_topup(
                "wallet-1",
                &super::WalletTopUpInput {
                    external_id: "topup-1".to_string(),
                    amount_credits: 500,
                },
            )
            .await
            .expect("create wallet topup");

        assert_eq!(checkout.payment_url, "https://pay.example/checkout");
        assert_eq!(checkout.lago_invoice_id.as_deref(), Some("invoice-1"));
        assert_eq!(checkout.payment_provider.as_deref(), Some("stripe"));
    }

    #[tokio::test]
    async fn create_wallet_topup_waits_for_invoice_finalization() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let invoice_polls = std::sync::Arc::new(AtomicUsize::new(0));
        let finalized_before_url = std::sync::Arc::new(AtomicUsize::new(0));
        let polls = invoice_polls.clone();
        let gate = finalized_before_url.clone();
        let gate_check = finalized_before_url.clone();

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/wallet_transactions",
                    // Create response carries no invoice id yet: attachment
                    // is asynchronous on the Lago side.
                    axum::routing::post(|| async {
                        axum::Json(json!({
                            "wallet_transaction": { "id": "txn-wait" }
                        }))
                    }),
                )
                .route(
                    "/api/v1/wallets/wallet-1/wallet_transactions",
                    axum::routing::get(|| async {
                        axum::Json(json!({
                            "wallet_transactions": [
                                { "lago_id": "txn-wait", "lago_invoice_id": "invoice-wait" }
                            ]
                        }))
                    }),
                )
                .route(
                    "/api/v1/invoices/invoice-wait",
                    axum::routing::get(move || {
                        let polls = polls.clone();
                        let gate = gate.clone();
                        async move {
                            let status = if polls.fetch_add(1, AtomicOrdering::SeqCst) < 1 {
                                "draft"
                            } else {
                                gate.store(1, AtomicOrdering::SeqCst);
                                "finalized"
                            };
                            axum::Json(json!({
                                "invoice": { "lago_id": "invoice-wait", "status": status }
                            }))
                        }
                    }),
                )
                .route(
                    "/api/v1/wallet_transactions/txn-wait/payment_url",
                    axum::routing::post(move || {
                        let gate = gate_check.clone();
                        async move {
                            assert_eq!(
                                gate.load(AtomicOrdering::SeqCst),
                                1,
                                "payment URL must not be requested before finalization"
                            );
                            axum::Json(json!({
                                "wallet_transaction_payment_details": {
                                    "payment_url": "https://pay.example/finalized",
                                    "payment_provider": "stripe"
                                }
                            }))
                        }
                    }),
                ),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let checkout = client
            .create_wallet_topup(
                "wallet-1",
                &super::WalletTopUpInput {
                    external_id: "topup-wait".to_string(),
                    amount_credits: 1,
                },
            )
            .await
            .expect("create wallet topup");

        assert_eq!(checkout.payment_url, "https://pay.example/finalized");
        assert_eq!(checkout.lago_invoice_id.as_deref(), Some("invoice-wait"));
        assert!(invoice_polls.load(AtomicOrdering::SeqCst) >= 2);
    }

    #[tokio::test]
    async fn create_wallet_topup_never_mints_a_url_for_an_unfinalized_invoice() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let url_calls = std::sync::Arc::new(AtomicUsize::new(0));
        let url_counter = url_calls.clone();

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/wallet_transactions",
                    axum::routing::post(|| async {
                        axum::Json(json!({
                            "wallet_transaction": {
                                "id": "txn-stuck",
                                "lago_invoice_id": "invoice-stuck"
                            }
                        }))
                    }),
                )
                .route(
                    "/api/v1/invoices/invoice-stuck",
                    axum::routing::get(|| async {
                        axum::Json(json!({
                            "invoice": { "lago_id": "invoice-stuck", "status": "draft" }
                        }))
                    }),
                )
                .route(
                    "/api/v1/wallet_transactions/txn-stuck/payment_url",
                    axum::routing::post(move || {
                        let calls = url_counter.clone();
                        async move {
                            calls.fetch_add(1, AtomicOrdering::SeqCst);
                            axum::Json(json!({}))
                        }
                    }),
                ),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let error = client
            .create_wallet_topup(
                "wallet-1",
                &super::WalletTopUpInput {
                    external_id: "topup-stuck".to_string(),
                    amount_credits: 1,
                },
            )
            .await
            .expect_err("must fail when the invoice never finalizes");

        assert!(error.to_string().contains("not finalized"));
        assert_eq!(
            url_calls.load(AtomicOrdering::SeqCst),
            0,
            "a draft invoice must never get a checkout session"
        );
    }

    #[tokio::test]
    async fn create_wallet_topup_rejects_undocumented_payment_url_response_shape() {
        async fn create_topup(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let wt = &body["wallet_transaction"];
            assert_eq!(wt["paid_credits"].as_str(), Some("500"), "paid_credits");
            assert_eq!(
                wt["granted_credits"].as_str(),
                Some("0"),
                "granted_credits must be 0 for a paid top-up"
            );
            assert_eq!(
                wt["invoice_requires_successful_payment"].as_bool(),
                Some(true),
                "paid top-up must require successful payment before settlement"
            );
            axum::Json(json!({
                "wallet_transaction": {
                    "lago_id": "txn-1",
                    "lago_invoice_id": "invoice-1"
                }
            }))
        }

        async fn generate_payment_url() -> axum::Json<serde_json::Value> {
            axum::Json(json!({
                "wallet_transaction_payment_details": {
                    "checkout_url": "https://pay.example/generated",
                    "payment_provider_code": "stripe"
                }
            }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/wallet_transactions",
                    axum::routing::post(create_topup),
                )
                .route(
                    "/api/v1/wallet_transactions/txn-1/payment_url",
                    axum::routing::post(generate_payment_url),
                )
                .route(
                    "/api/v1/invoices/invoice-1",
                    axum::routing::get(|| async {
                        axum::Json(json!({
                            "invoice": { "lago_id": "invoice-1", "status": "finalized" }
                        }))
                    }),
                ),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let error = client
            .create_wallet_topup(
                "wallet-1",
                &super::WalletTopUpInput {
                    external_id: "topup-1".to_string(),
                    amount_credits: 500,
                },
            )
            .await
            .expect_err("undocumented payment URL response shape must fail");

        assert!(
            error
                .to_string()
                .contains("payment URL response did not include a payment URL")
        );
    }

    #[tokio::test]
    async fn provisioning_2468_subscription_conflict_without_readback_is_not_success() {
        async fn subscription_not_found() -> axum::http::StatusCode {
            axum::http::StatusCode::NOT_FOUND
        }

        async fn create_subscription() -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
            (
                axum::http::StatusCode::CONFLICT,
                axum::Json(json!({ "code": "value_already_exist", "error": "exists" })),
            )
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/subscriptions/owner-1:starter",
                    axum::routing::get(subscription_not_found),
                )
                .route(
                    "/api/v1/subscriptions",
                    axum::routing::post(create_subscription),
                ),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        assert!(
            client
                .ensure_subscription("owner-1", "starter")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn wallet_transactions_parse_traceable_purchase_fields() {
        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/wallets/wallet-1/wallet_transactions",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "wallet_transactions": [{
                        "lago_id": "txn-purchase-1",
                        "status": "settled",
                        "transaction_status": "purchased",
                        "transaction_type": "inbound",
                        "credit_amount": "12.50000",
                        "remaining_credit_amount": "3.25000",
                        "settled_at": "2025-08-20T12:00:00Z",
                        "created_at": "2025-08-20T11:59:00Z"
                    }]
                }))
            }),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let transactions = client
            .wallet_transactions("wallet-1")
            .await
            .expect("wallet transactions");

        assert_eq!(transactions.len(), 1);
        assert_eq!(transactions[0].id, "txn-purchase-1");
        assert_eq!(
            transactions[0].credit_amount,
            crate::models::credits::Credits::from_micros(12_500_000)
        );
        assert_eq!(
            transactions[0].remaining_credit,
            Some(crate::models::credits::Credits::from_micros(3_250_000))
        );
        assert_eq!(
            transactions[0].settled_at.map(|value| value.timestamp()),
            Some(1_755_691_200)
        );
    }

    #[tokio::test]
    async fn void_wallet_credits_sends_lago_five_decimal_amount() {
        async fn create_void(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::Json<serde_json::Value> {
            let transaction = &body["wallet_transaction"];
            assert_eq!(transaction["wallet_id"], "wallet-1");
            assert_eq!(transaction["voided_credits"], "1.23456");
            assert_eq!(
                transaction["name"],
                "NyxID purchased-credit expiry expiry-operation-1"
            );
            axum::Json(json!({
                "wallet_transactions": [{ "lago_id": "txn-void-1" }]
            }))
        }

        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/wallet_transactions",
            axum::routing::post(create_void),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let transaction_id = client
            .void_wallet_credits(
                "wallet-1",
                crate::models::credits::Credits::from_micros(1_234_560),
                "expiry-operation-1",
            )
            .await
            .expect("void credits");

        assert_eq!(transaction_id, "txn-void-1");
    }

    #[tokio::test]
    async fn wallet_transaction_pagination_fails_closed_at_safety_cap() {
        async fn full_page() -> axum::Json<serde_json::Value> {
            let transactions: Vec<_> = (0..WALLET_TRANSACTION_PAGE_SIZE)
                .map(|index| {
                    json!({
                        "lago_id": format!("transaction-{index}"),
                        "status": "settled",
                        "transaction_status": "purchased",
                        "transaction_type": "inbound",
                        "credit_amount": "1.00000",
                        "remaining_credit_amount": "1.00000",
                        "created_at": "2025-01-01T00:00:00Z"
                    })
                })
                .collect();
            axum::Json(json!({ "wallet_transactions": transactions }))
        }
        let base_url = spawn_lago_mock(axum::Router::new().route(
            "/api/v1/wallets/wallet-1/wallet_transactions",
            axum::routing::get(full_page),
        ))
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let error = client
            .wallet_transactions("wallet-1")
            .await
            .expect_err("truncated history must fail closed");

        assert!(error.to_string().contains("safe pagination limit"));
    }

    #[test]
    fn usage_event_uses_wallet_funded_decimal_quantity() {
        let now = chrono::Utc::now();
        let mut row = crate::models::usage_meter::UsageMeterRow {
            model_tariff: None,
            org_channel_guest: None,
            workspace_execution: None,
            stuck_request_exit: None,
            rollup_pending: true,
            id: "row-1".to_string(),
            transaction_id: "tx-1".to_string(),
            billing_request_id: "request-1".to_string(),
            layer: crate::models::usage_meter::BillingLayer::Platform,
            flush_seq: None,
            billing_owner_id: "owner-1".to_string(),
            wallet_id: Some("wallet-1".to_string()),
            actor_user_id: "owner-1".to_string(),
            api_key_id: None,
            assistant_source: None,
            turn_usage: None,
            requested_model_label: None,
            user_service_id: None,
            service_id: Some("service-1".to_string()),
            service_slug: Some("service-one".to_string()),
            metric: crate::models::service_billing::BillingMetric::Requests,
            lago_metric_code: "platform_svc_service-one".to_string(),
            operation: None,
            credential_class: crate::models::usage_meter::CredentialClass::UserOwned,
            model: None,
            reported_model: None,
            token_breakdown: None,
            audio_tokens: None,
            image_tokens: None,
            reserved_credits: crate::models::credits::Credits::from_whole(1),
            funding: Some(crate::models::usage_meter::UsageFunding {
                settled: true,
                wallet_charge_credits: Some(crate::models::credits::Credits::from_whole(1)),
                lago_billable_quantity_micros: Some(250_000),
                settled_at: Some(now),
                ..Default::default()
            }),
            quantity: Some(1),
            pending_resale_quantity: None,
            pending_platform_usage: None,
            usage_checkpoint: None,
            realtime_session: None,
            pool_attempt: None,
            machine_usage: None,
            status: crate::models::usage_meter::UsageStatus::Finalized,
            forwarded: true,
            released: true,
            lago_acked: false,
            attempt: 0,
            settlement_attempts: 0,
            settlement_next_retry_at: None,
            created_at: now,
            updated_at: now,
            finalized_at: Some(now),
            expires_at: None,
            last_error: None,
        };

        let event = LagoEvent::from_usage_row(&row, Some("subscription-1".to_string()))
            .expect("Lago event");

        assert_eq!(event.properties.quantity, json!("0.250000"));

        row.funding
            .as_mut()
            .expect("funding")
            .lago_billable_quantity_micros = Some(2_000_000);
        let whole_event = LagoEvent::from_usage_row(&row, Some("subscription-1".to_string()))
            .expect("whole-number Lago event");
        assert_eq!(whole_event.properties.quantity, json!(2));
    }

    #[tokio::test]
    async fn batch_event_push_falls_back_to_single_event_endpoint() {
        async fn batch_unsupported() -> axum::http::StatusCode {
            axum::http::StatusCode::NOT_FOUND
        }

        async fn create_event() -> axum::Json<serde_json::Value> {
            axum::Json(json!({ "event": { "lago_id": "evt_1" } }))
        }

        let base_url = spawn_lago_mock(
            axum::Router::new()
                .route(
                    "/api/v1/events/batch",
                    axum::routing::post(batch_unsupported),
                )
                .route("/api/v1/events", axum::routing::post(create_event)),
        )
        .await;
        let client = LagoClient::new(base_url, "test-key".to_string()).expect("client");

        let acks = client
            .record_events_batch(&[LagoEvent {
                transaction_id: "tx-1".to_string(),
                external_customer_id: Some("owner-1".to_string()),
                external_subscription_id: None,
                code: "platform_requests".to_string(),
                timestamp: 1,
                properties: LagoEventProperties {
                    quantity: serde_json::json!(1),
                    model: None,
                    service_code: Some("svc".to_string()),
                    layer: Some("platform".to_string()),
                },
            }])
            .await
            .expect("batch fallback");

        assert_eq!(acks[0].transaction_id, "tx-1");
    }
}

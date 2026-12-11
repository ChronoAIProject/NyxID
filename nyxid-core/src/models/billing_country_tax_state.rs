//! Prospective country-tax readiness; no buyer names, addresses or identifiers.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const COLLECTION_NAME: &str = "billing_country_tax_states";
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CountryTaxReadiness {
    PendingCheckoutCapture,
    PendingEvaluation,
    MissingBillingCountry,
    Ready,
    TaxAssignmentUnsupported,
    NonSgReviewRequired,
    CountryChangeReviewRequired,
    TaxConfigConflict,
    PolicyMisconfigured,
    EuAutoTaxGuardHeld,
    ProviderRetryPending,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CountryTaxOperation {
    pub operation_id: String,
    pub customer_external_id: String,
    pub expected_customer_id: String,
    pub expected_billing_entity_code: String,
    pub expected_customer_country: String,
    pub expected_currency: Option<String>,
    pub expected_timezone: Option<String>,
    pub tax_code: String,
    pub expected_rate_percent: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CountryTaxReceipt {
    #[serde(default)]
    pub draft_refresh_pending: bool,
    #[serde(flatten)]
    pub request: CountryTaxOperation,
    pub outcome: String,
    pub observed_tax_codes: Vec<String>,
    pub created_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BillingCountryTaxState {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub status: CountryTaxReadiness,
    pub reason: String,
    pub revision: i64,
    pub lago_customer_id: String,
    pub evaluated_profile_version: i64,
    pub country: Option<String>,
    pub verified_country: Option<String>,
    pub managed_country: Option<String>,
    pub managed_tax_code: Option<String>,
    pub effective_tax_fingerprint: Option<String>,
    pub pending_checkout_id: Option<String>,
    // This complete immutable request survives GET404, quiet-window expiry,
    // profile edits and process interruption until a definitive receipt exists.
    pub pending_operation: Option<CountryTaxOperation>,
    pub attempts: i32,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub next_retry_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

//! Editable buyer details. Financial wallet records never carry this PII.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const COLLECTION_NAME: &str = "billing_profiles";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BillingCustomerType {
    #[default]
    Individual,
    Company,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BillingProfileSyncStatus {
    NotProvisioned,
    Synced,
    PendingRetry,
    HeldTaxGuard,
}
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BillingAddress {
    pub line1: Option<String>,
    pub line2: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: String,
}
impl std::fmt::Debug for BillingAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BillingAddress([REDACTED])")
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct BillingProfile {
    #[serde(default)]
    pub stripe_resync_epoch: i64,
    #[serde(default)]
    pub checkout_tax_id_closed: bool,
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub version: i64,
    pub customer_type: BillingCustomerType,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub tax_id: Option<String>,
    pub address: Option<BillingAddress>,
    pub source: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    pub lago_sync_status: BillingProfileSyncStatus,
    pub lago_synced_version: i64,
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub lago_synced_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub stripe_synced_version: i64,
    pub sync_claim_id: Option<String>,
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub sync_claim_until: Option<DateTime<Utc>>,
    pub sync_retry_count: u32,
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub sync_next_retry_at: Option<DateTime<Utc>>,
    pub lago_sync_error: Option<String>,
}
impl std::fmt::Debug for BillingProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BillingProfile")
            .field("version", &self.version)
            .field("lago_sync_status", &self.lago_sync_status)
            .field("buyer", &"[REDACTED]")
            .finish()
    }
}

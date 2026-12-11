use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{billing_target::BillingServiceScope, credits::Credits};

pub const COLLECTION_NAME: &str = "billing_credit_transfers";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreditTransferSourceKind {
    Grant,
    Wallet,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreditTransferTriggerKind {
    Manual,
    LinkedAuto,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreditTransferStatus {
    Pending,
    SourceHeld,
    ProviderCommitted,
    ManualReviewRequired,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BillingCreditTransfer {
    #[serde(rename = "_id")]
    pub id: String,
    pub idempotency_key: String,
    pub request_fingerprint: String,
    pub trigger_kind: CreditTransferTriggerKind,
    pub funding_link_id: Option<String>,
    pub funding_link_revision: Option<i64>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub funding_link_period_start: Option<DateTime<Utc>>,
    pub actor_user_id: String,
    pub source_owner_id: String,
    pub destination_owner_id: String,
    pub source_kind: CreditTransferSourceKind,
    pub source_grant_id: Option<String>,
    pub destination_grant_id: Option<String>,
    #[serde(with = "super::credits::whole")]
    pub amount: Credits,
    pub status: CreditTransferStatus,
    #[serde(default)]
    pub provider_input: Option<String>,
    #[serde(default)]
    pub provider_receipt: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub lease_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub processing_token: Option<String>,
    #[serde(default)]
    pub recovery_attempts: i32,
    pub note: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub grant_expires_at: Option<DateTime<Utc>>,
    pub grant_scope: Option<BillingServiceScope>,
    pub grant_has_service_limits: bool,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub completed_at: Option<DateTime<Utc>>,
}

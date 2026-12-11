use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{billing_credit_transfer::CreditTransferSourceKind, credits::Credits};

pub const COLLECTION_NAME: &str = "billing_funding_links";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FundingLinkStatus {
    PendingOrgApproval,
    Active,
    Paused,
    Revoked,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FundingLinkPeriodKind {
    Daily,
    Weekly,
    Monthly,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BillingFundingLink {
    #[serde(rename = "_id")]
    pub id: String,
    pub org_id: String,
    pub donor_user_id: String,
    pub revision: i64,
    pub consent_revision: i64,
    pub status: FundingLinkStatus,
    #[serde(default)]
    pub paused_by_donor: bool,
    #[serde(default)]
    pub paused_by_org: bool,
    pub allowed_source_kinds: Vec<CreditTransferSourceKind>,
    #[serde(with = "super::credits::whole")]
    pub threshold: Credits,
    #[serde(with = "super::credits::whole")]
    pub replenish_amount: Credits,
    pub period_kind: Option<FundingLinkPeriodKind>,
    #[serde(default, with = "super::credits::whole::optional")]
    pub period_limit: Option<Credits>,
    #[serde(with = "super::credits::whole")]
    pub total_limit: Credits,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub expires_at: Option<DateTime<Utc>>,
    pub cooldown_secs: i64,
    #[serde(with = "super::credits::whole")]
    pub total_reserved: Credits,
    #[serde(with = "super::credits::whole")]
    pub total_transferred: Credits,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub current_period_start: Option<DateTime<Utc>>,
    #[serde(with = "super::credits::whole")]
    pub current_period_reserved: Credits,
    #[serde(with = "super::credits::whole")]
    pub current_period_transferred: Credits,
    pub active_replenishment_transfer_id: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub last_replenished_at: Option<DateTime<Utc>>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub last_failure_code: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub consented_at: DateTime<Utc>,
    pub consented_by: String,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub org_approved_at: Option<DateTime<Utc>>,
    pub org_approved_by: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<String>,
    pub revoked_reason: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

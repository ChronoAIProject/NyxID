use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{billing_target::BillingTargetKind, credits::Credits};

pub const COLLECTION_NAME: &str = "credit_refills";
pub const ITEMS_COLLECTION_NAME: &str = "credit_refill_items";

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RefillMode {
    #[default]
    Fill,
    Add,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RefillState {
    Previewing,
    Ready,
    Running,
    Completed,
    Stopped,
    Stale,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreditRefill {
    #[serde(rename = "_id")]
    pub id: String,
    pub created_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub confirmed_at: Option<DateTime<Utc>>,
    pub schedule_id: String,
    pub mode: RefillMode,
    pub target_kind: BillingTargetKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_user_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_org_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_group_ids: Vec<String>,
    pub state: RefillState,
    pub people: i64,
    pub missing: i64,
    pub nothing: i64,
    #[serde(with = "super::credits::whole")]
    pub maximum: Credits,
    pub processed: i64,
    pub skipped: i64,
    #[serde(with = "super::credits::whole")]
    pub issued: Credits,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub confirm_by: Option<DateTime<Utc>>,
    pub request_hash: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expected_updated_at: DateTime<Utc>,
    pub snapshot: bson::Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub calendar_start: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RefillAction {
    Seed,
    Fill,
    Add,
    Skip,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreditRefillItem {
    #[serde(rename = "_id")]
    pub id: String,
    pub refill_id: String,
    pub user_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub start: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub end: DateTime<Utc>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<DateTime<Utc>>,
    pub action: RefillAction,
    #[serde(with = "super::credits::whole")]
    pub ceiling: Credits,
}

pub(crate) fn zero(value: &i64) -> bool {
    *value == 0
}

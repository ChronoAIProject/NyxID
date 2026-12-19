use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "ownership_transfers";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OwnershipTransfer {
    #[serde(rename = "_id")]
    pub id: String,
    pub actor_user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_api_key_id: Option<String>,
    /// Persist Tool authority requirements for replay after deletion or conversion.
    #[serde(default)]
    pub tool_transfer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_memory: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapping_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_automation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconfigure_webhook: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reset_policies: Vec<super::trigger_schedule::AutomationPolicyReset>,
    /// Acceptance lookup after the pending invitation expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_id: Option<String>,
    pub resource_kind: String,
    pub resource_id: String,
    pub previous_owner_user_id: String,
    pub new_owner_user_id: String,
    pub preview_version: String,
    pub retired_routes: u64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

pub const PENDING_COLLECTION_NAME: &str = "pending_ownership_transfers";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseOutcome {
    Declined,
    Withdrawn,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ClosedTransfer {
    pub outcome: CloseOutcome,
    pub actor_fingerprint: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PendingTransfer {
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub accepted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<ClosedTransfer>,
    #[serde(rename = "_id")]
    pub request_id: String,
    pub invitation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_memory: Option<bool>,
    pub actor_user_id: String,
    pub actor_api_key_id: Option<String>,
    pub actor_session_id: Option<String>,
    #[serde(default)]
    pub actor_ip_address: Option<String>,
    #[serde(default)]
    pub actor_user_agent: Option<String>,
    #[serde(default)]
    pub actor_key_name: Option<String>,
    pub first_party_human: bool,
    pub platform_authority: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_transfer: Option<bool>,
    pub resource_kind: String,
    pub resource_id: String,
    pub resource_name: String,
    pub previous_owner_user_id: String,
    pub new_owner_user_id: String,
    pub preview_version: String,
    pub routes_to_retire: u64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

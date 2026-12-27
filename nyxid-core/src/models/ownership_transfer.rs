use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "ownership_transfers";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OwnershipTransfer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<HandoverReceipt>,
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Departure {
    pub org_id: String,
    pub membership_id: String,
    pub revoked_at: bson::DateTime,
    pub eligibility_revision: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Handover {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<Box<Departure>>,
    pub draft: bool,
    #[serde(default)]
    pub counts: std::collections::BTreeMap<String, u32>,
    #[serde(default)]
    pub has_required_actions: bool,
    pub specialists: std::collections::BTreeMap<String, bool>,
    pub connections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_bots: Vec<String>,
    pub automations: Vec<String>,
    pub exclude: Vec<String>,
    pub items: Vec<HandoverItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HandoverItem {
    pub slot: String,
    pub kind: String,
    pub source_id: String,
    pub version: String,
    pub include_memory: Option<bool>,
    pub destination_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HandoverAction {
    pub slot: String,
    pub slug: Option<String>,
    pub action: String,
    pub affected: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HandoverReceipt {
    pub items: Vec<HandoverItem>,
    pub checklist: Vec<HandoverAction>,
    #[serde(default)]
    pub reconnect: Vec<ReconnectSlot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReconnectSlot {
    pub slot: String,
    pub slug: String,
    pub catalog: String,
    pub provider: Option<String>,
    pub scopes: Vec<String>,
    pub grants: Vec<ReconnectGrant>,
    pub automations: Vec<String>,
    pub installed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_service: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReconnectGrant {
    pub specialist: String,
    pub operations: Option<super::agent_operation_scope::AgentOperationScope>,
    pub guest_operations: Option<super::agent_operation_scope::AgentOperationScope>,
    pub guest_level: super::assistant_agent::GuestAccess,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<Handover>,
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

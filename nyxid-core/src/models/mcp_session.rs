use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_ACTIVATED_SERVICES: usize = 20;
pub const MCP_SESSION_MAX_IDLE_SECS: u64 = 30 * 24 * 3600;
pub const MCP_SESSION_COLLECTION: &str = "mcp_sessions";
pub const MCP_SESSION_SLOT_COLLECTION: &str = "mcp_session_slots";
pub const DEFAULT_MCP_NOTIFICATION_TTL_SECS: u64 = 30 * 24 * 3600;
pub const DEFAULT_MCP_NOTIFICATION_POLL_INTERVAL_MILLIS: u64 = 250;

pub const MAX_PER_USER_SESSIONS: usize = 50;
pub const SESSION_RECLAIM_IDLE_SECS: i64 = 3600;
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct McpSessionRecord {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub client_info: Option<String>,
    #[serde(default)]
    pub activated_service_ids: Vec<String>,
    #[serde(default)]
    pub proxy_authorized: bool,
    /// Whether the session may authenticate on its own after the bearer token
    /// that created it is missing or expired. Only unrestricted first-party
    /// access tokens set it; rows written before this field read as false, so
    /// they must re-present a live credential.
    #[serde(default)]
    pub session_fallback_allowed: bool,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub notification_sequence: i64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::models::bson_datetime::optional"
    )]
    pub absolute_expires_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub last_active_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct McpSessionSlot {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub session_id: String,
    pub slot: i32,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpSessionAccess {
    pub user_id: String,
    pub created_at: DateTime<Utc>,
    pub proxy_authorized: bool,
    pub session_fallback_allowed: bool,
    pub parent_session_id: Option<String>,
}

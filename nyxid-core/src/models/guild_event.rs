//! Shared receipt for a signed runtime push. Never store the webhook or its actors.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "guild_events";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    pub event_id: String,
    pub runtime_id: String,
    pub workspace_id: String,
    pub sequence: i64,
    pub event_type: String,
    /// Binds the original type, subject and time without retaining free-form values.
    pub envelope_hash: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    pub item: String,
    pub run: Option<String>,
    pub fence: Option<i64>,
    pub lost: bool,
    pub member_resume: bool,
    pub authorization_pause: bool,
    pub revision: Option<i64>,
    pub guidance: Option<String>,
    pub requester: bool,
    pub ask: Option<String>,
    pub creator_hash: Option<String>,
    pub recipient_hash: Option<String>,
    pub assignee_changed: bool,
    pub status: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(flatten)]
    pub identity: Identity,
    /// Opaque remote references only. Earlier receipts have no routing effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
    /// Includes coordinator asks which have no item route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<String>,
    /// Hint for a live reader only. Never a work or message route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_item: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub received_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

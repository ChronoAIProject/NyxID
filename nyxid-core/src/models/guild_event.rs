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

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(flatten)]
    pub identity: Identity,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub received_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

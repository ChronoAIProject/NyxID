use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "social_invite_flows";

#[derive(Serialize, Deserialize)]
pub struct SocialInviteFlow {
    #[serde(rename = "_id")]
    pub id: String,
    pub state_hash: String,
    pub provider: String,
    pub callback_origin: String,
    /// None for an unrecognized code. Returning users can still sign in.
    #[serde(default)]
    pub invite_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

crate::errors::redacted_debug!(SocialInviteFlow);

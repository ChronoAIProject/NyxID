use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "gemini_call_signatures";

#[derive(Serialize, Deserialize)]
pub(crate) struct GeminiCallSignature {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub public_model: String,
    pub call_id: String,
    #[serde(with = "super::bson_bytes::required")]
    pub signature_encrypted: Vec<u8>,
    pub encryption_version: Option<u8>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

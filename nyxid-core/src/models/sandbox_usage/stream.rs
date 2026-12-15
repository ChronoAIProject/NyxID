use bson::DateTime;
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "sandbox_usage_streams_v1";

#[derive(Deserialize, Serialize)]
pub struct StreamRecord {
    #[serde(rename = "_id")]
    pub stream_id: String,
    pub producer_namespace: String,
    pub producer_id: String,
    pub sandbox_id: String,
    pub source_epoch: String,
    pub basis: String,
    pub owner_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    pub highest: i64,
    pub custody: i64,
    pub custody_digest: Option<String>,
    pub validated: i64,
    pub validated_digest: Option<String>,
    pub revision: i64,
    pub validation_due: bool,
    pub next_attempt_at: DateTime,
}

use super::types::StatementStatus;
use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "sandbox_usage_completeness_v1";

#[derive(Deserialize, Serialize)]
pub struct StatementRecord {
    #[serde(rename = "_id")]
    pub receipt_id: String,
    pub producer_namespace: String,
    pub producer_id: String,
    pub statement_id: String,
    pub sandbox_id: String,
    pub source_epoch: String,
    pub basis: String,
    pub minute_start_ms: i64,
    pub revision: i64,
    pub owner_id: Option<String>,
    pub statement_digest: String,
    #[serde(default)]
    pub covered_events: Vec<String>,
    pub payload: Binary,
    pub accepted_at: DateTime,
    pub status: StatementStatus,
    pub next_attempt_at: DateTime,
}

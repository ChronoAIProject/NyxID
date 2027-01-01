use super::types::{FinancialStatus, OwnerStatus, ValidationReason, ValidationStatus};
use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "sandbox_usage_events_v1";

#[derive(Deserialize, Serialize)]
pub struct EventRecord {
    #[serde(rename = "_id")]
    pub receipt_id: String,
    pub producer_namespace: String,
    pub event_id: String,
    pub stream_id: String,
    pub sequence: i64,
    pub payload_digest: String,
    pub source_digest: String,
    pub source_revisions: Vec<i64>,
    #[serde(default)]
    pub correction: bool,
    pub payload: Binary,
    pub accepted_at: DateTime,
    pub owner_id: Option<String>,
    pub validation_status: ValidationStatus,
    pub validation_reason: Option<ValidationReason>,
    pub owner_status: OwnerStatus,
    pub financial_status: FinancialStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_delay_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untried_siblings: Option<bool>,
    pub next_attempt_at: DateTime,
    #[serde(default)]
    pub next_application_fact: u32,
    #[serde(default)]
    pub has_applied_facts: bool,
}

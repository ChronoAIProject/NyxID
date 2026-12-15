use super::types::FactApplicationStatus;
use crate::models::service_billing::BillingMetric;
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "sandbox_usage_fact_heads_v1";

#[derive(Deserialize, Serialize)]
pub struct FactHead {
    #[serde(rename = "_id")]
    pub id: String,
    pub producer_namespace: String,
    pub fact_id: String,
    pub metric: BillingMetric,
    pub source_keys: Vec<String>,
    pub owner_id: String,
    pub service_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub evidence_revision: i64,
    pub application_id: String,
    pub status: FactApplicationStatus,
}

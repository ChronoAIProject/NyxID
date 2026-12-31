use super::types::{FactApplicationStatus, PricedQuantity, ProviderTarget};
use crate::models::{credits::Credits, service_billing::BillingMetric};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "sandbox_usage_applications_v1";

#[derive(Deserialize, Serialize)]
pub struct Application {
    #[serde(rename = "_id")]
    pub id: String,
    pub producer_namespace: String,
    pub fact_id: String,
    pub evidence_revision: i64,
    pub metric: BillingMetric,
    pub policy_epoch: String,
    pub event_digest: String,
    pub completeness_digest: String,
    pub owner_id: String,
    pub service_id: String,
    pub target: Option<ProviderTarget>,
    pub status: FactApplicationStatus,
    pub cumulative: Vec<PricedQuantity>,
    /// Provider rows represent only the change relative to the predecessor.
    pub deliveries: Vec<ApplicationDelivery>,
}

#[derive(Deserialize, Serialize)]
pub struct ApplicationDelivery {
    pub row_id: String,
    pub segment: usize,
    pub quantity: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet_quantity_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<crate::models::usage_meter::GrantConsumptionAllocation>,
    #[serde(with = "crate::models::credits::whole")]
    pub base: Credits,
    #[serde(with = "crate::models::credits::whole")]
    pub tax: Credits,
}

//! Retained historical Machine runtime rate model.
//!
//! Hosted Remote Machines are removed, but historical synced rate rows remain in
//! `machine_runtime_rates` so Lago plan sync (`billing/plan_sync/desired.rs`)
//! and unacked usage-row verification (`billing/reconcile.rs`) stay consistent
//! with existing financial records.
use super::{
    credits::Credits,
    service_billing::{BillingMetric, PricingSyncStatus},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const RATE_COLLECTION: &str = "machine_runtime_rates";

/// Historical rates could only describe this original fixed profile.
pub const HISTORICAL_PROFILE_VERSION: &str = "remote-machine";

fn historical_profile_version() -> String {
    HISTORICAL_PROFILE_VERSION.into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MachineRuntimeRate {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(default = "historical_profile_version")]
    pub profile_version: String,
    pub metric: BillingMetric,
    pub lago_metric_code: String,
    pub plan_code: String,
    #[serde(with = "crate::models::credits::whole")]
    pub credits_per_second: Credits,
    pub sync_status: PricingSyncStatus,
    pub retired: bool,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

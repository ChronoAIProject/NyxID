use serde::{Deserialize, Serialize};

use crate::models::{billing_tax_profile::AppliedUsageTax, credits::Credits};

#[derive(Deserialize, Eq, PartialEq)]
pub struct PolicyStreamFence {
    pub stream_id: String,
    pub sequence: i64,
    pub digest: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    Pending,
    Validated,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationReason {
    StreamNotOpen,
    PredecessorMissing,
    SourceGap,
    InvalidEvidence,
    UnsupportedRevision,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerStatus {
    Resolved,
    Unresolved,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinancialStatus {
    Shadow,
    Pending,
    Applied,
    Held,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatementStatus {
    Pending,
    Validated,
    Superseded,
    Rejected,
}

/// One priced time interval of a fact. Corrections keep these boundaries and rates.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PriceSegment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub rate_card_id: String,
    pub rate_card_version: i64,
    pub lago_metric_code: String,
    #[serde(with = "crate::models::credits::whole")]
    pub rate: Credits,
    pub tax: Option<AppliedUsageTax>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PricedQuantity {
    pub price: PriceSegment,
    pub quantity: i64,
    #[serde(with = "crate::models::credits::whole")]
    pub base: Credits,
    #[serde(with = "crate::models::credits::whole")]
    pub tax: Credits,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProviderTarget {
    pub wallet_id: String,
    pub provider_wallet_id: String,
    pub customer_id: String,
    pub subscription_id: String,
    pub plan_code: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FactApplicationStatus {
    Shadow,
    Applied,
}

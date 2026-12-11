use mongodb::bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

use super::{
    billing_tax_profile::AppliedUsageTax, credits::Credits, service_billing::BillingMetric,
};

pub(crate) const EVENTS: &str = "sandbox_usage_events_v1";
pub(crate) const STREAMS: &str = "sandbox_usage_streams_v1";
pub(crate) const COMPLETENESS: &str = "sandbox_usage_completeness_v1";
pub(crate) const APPLICATIONS: &str = "sandbox_usage_applications_v1";
pub(crate) const FACT_HEADS: &str = "sandbox_usage_fact_heads_v1";
pub(crate) const POLICY_EPOCHS: &str = "sandbox_usage_policy_epochs_v1";
pub(crate) const PREPAID_POLICIES: &str = "sandbox_prepaid_policies_v1";

#[derive(Deserialize)]
pub(crate) struct PrepaidPolicy {
    pub(crate) schema_version: i32,
    pub(crate) policy_version: String,
    pub(crate) currency: String,
    #[serde(with = "super::credits::whole")]
    pub(crate) buffer_credits: Credits,
    pub(crate) effective_at_ms: i64,
    pub(crate) revision: i64,
}

/// Authored by the prospective policy administration path, never by custody.
#[derive(Deserialize, Eq, PartialEq)]
pub(crate) struct PolicyEpoch {
    pub(crate) account_ref: String,
    pub(crate) service_id: String,
    pub(crate) producer_namespace: String,
    pub(crate) policy_epoch: String,
    pub(crate) effective_at_ms: i64,
    pub(crate) stream_fences: Vec<PolicyStreamFence>,
}

#[derive(Deserialize, Eq, PartialEq)]
pub(crate) struct PolicyStreamFence {
    pub(crate) stream_id: String,
    pub(crate) sequence: i64,
    pub(crate) digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ValidationStatus {
    Pending,
    Validated,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ValidationReason {
    StreamNotOpen,
    PredecessorMissing,
    SourceGap,
    InvalidEvidence,
    UnsupportedRevision,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OwnerStatus {
    Resolved,
    Unresolved,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FinancialStatus {
    Shadow,
    Pending,
    Applied,
    Held,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct EventRecord {
    #[serde(rename = "_id")]
    pub(crate) receipt_id: String,
    pub(crate) producer_namespace: String,
    pub(crate) event_id: String,
    pub(crate) stream_id: String,
    pub(crate) sequence: i64,
    pub(crate) payload_digest: String,
    pub(crate) source_digest: String,
    pub(crate) source_revisions: Vec<i64>,
    #[serde(default)]
    pub(crate) correction: bool,
    pub(crate) payload: Binary,
    pub(crate) accepted_at: DateTime,
    pub(crate) owner_id: Option<String>,
    pub(crate) validation_status: ValidationStatus,
    pub(crate) validation_reason: Option<ValidationReason>,
    pub(crate) owner_status: OwnerStatus,
    pub(crate) financial_status: FinancialStatus,
    pub(crate) next_attempt_at: DateTime,
    #[serde(default)]
    pub(crate) next_application_fact: u32,
    #[serde(default)]
    pub(crate) has_applied_facts: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct StreamRecord {
    #[serde(rename = "_id")]
    pub(crate) stream_id: String,
    pub(crate) producer_namespace: String,
    pub(crate) producer_id: String,
    pub(crate) sandbox_id: String,
    pub(crate) source_epoch: String,
    pub(crate) basis: String,
    pub(crate) owner_fingerprint: String,
    pub(crate) highest: i64,
    pub(crate) custody: i64,
    pub(crate) custody_digest: Option<String>,
    pub(crate) validated: i64,
    pub(crate) validated_digest: Option<String>,
    pub(crate) revision: i64,
    pub(crate) validation_due: bool,
    pub(crate) next_attempt_at: DateTime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StatementStatus {
    Pending,
    Validated,
    Superseded,
    Rejected,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct StatementRecord {
    #[serde(rename = "_id")]
    pub(crate) receipt_id: String,
    pub(crate) producer_namespace: String,
    pub(crate) producer_id: String,
    pub(crate) statement_id: String,
    pub(crate) sandbox_id: String,
    pub(crate) source_epoch: String,
    pub(crate) basis: String,
    pub(crate) minute_start_ms: i64,
    pub(crate) revision: i64,
    pub(crate) owner_id: Option<String>,
    pub(crate) statement_digest: String,
    #[serde(default)]
    pub(crate) covered_events: Vec<String>,
    pub(crate) payload: Binary,
    pub(crate) accepted_at: DateTime,
    pub(crate) status: StatementStatus,
    pub(crate) next_attempt_at: DateTime,
}

/// One priced time interval of a fact. Corrections keep these boundaries and rates.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PriceSegment {
    pub(crate) start_ms: i64,
    pub(crate) end_ms: i64,
    pub(crate) rate_card_id: String,
    pub(crate) rate_card_version: i64,
    pub(crate) lago_metric_code: String,
    #[serde(with = "super::credits::whole")]
    pub(crate) rate: Credits,
    pub(crate) tax: Option<AppliedUsageTax>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PricedQuantity {
    pub(crate) price: PriceSegment,
    pub(crate) quantity: i64,
    #[serde(with = "super::credits::whole")]
    pub(crate) base: Credits,
    #[serde(with = "super::credits::whole")]
    pub(crate) tax: Credits,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ProviderTarget {
    pub(crate) wallet_id: String,
    pub(crate) provider_wallet_id: String,
    pub(crate) customer_id: String,
    pub(crate) subscription_id: String,
    pub(crate) plan_code: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct FactHead {
    #[serde(rename = "_id")]
    pub(crate) id: String,
    pub(crate) producer_namespace: String,
    pub(crate) fact_id: String,
    pub(crate) metric: BillingMetric,
    pub(crate) source_keys: Vec<String>,
    pub(crate) owner_id: String,
    pub(crate) service_id: String,
    pub(crate) start_ms: i64,
    pub(crate) end_ms: i64,
    pub(crate) evidence_revision: i64,
    pub(crate) application_id: String,
    pub(crate) status: FactApplicationStatus,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FactApplicationStatus {
    Shadow,
    Applied,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Application {
    #[serde(rename = "_id")]
    pub(crate) id: String,
    pub(crate) producer_namespace: String,
    pub(crate) fact_id: String,
    pub(crate) evidence_revision: i64,
    pub(crate) metric: BillingMetric,
    pub(crate) policy_epoch: String,
    pub(crate) event_digest: String,
    pub(crate) completeness_digest: String,
    pub(crate) owner_id: String,
    pub(crate) service_id: String,
    pub(crate) target: Option<ProviderTarget>,
    pub(crate) status: FactApplicationStatus,
    pub(crate) cumulative: Vec<PricedQuantity>,
    /// Provider rows represent only the change relative to the predecessor.
    pub(crate) deliveries: Vec<ApplicationDelivery>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ApplicationDelivery {
    pub(crate) row_id: String,
    pub(crate) segment: usize,
    pub(crate) quantity: i64,
    #[serde(with = "super::credits::whole")]
    pub(crate) base: Credits,
    #[serde(with = "super::credits::whole")]
    pub(crate) tax: Credits,
}

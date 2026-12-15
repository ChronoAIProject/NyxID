use super::types::PolicyStreamFence;
use serde::Deserialize;

pub const COLLECTION_NAME: &str = "sandbox_usage_policy_epochs_v1";

/// Authored by the prospective policy administration path, never by custody.
#[derive(Deserialize, Eq, PartialEq)]
pub struct PolicyEpoch {
    pub account_ref: String,
    pub service_id: String,
    pub producer_namespace: String,
    pub policy_epoch: String,
    pub effective_at_ms: i64,
    pub stream_fences: Vec<PolicyStreamFence>,
}

use crate::models::credits::Credits;
use serde::Deserialize;

pub const COLLECTION_NAME: &str = "sandbox_prepaid_policies_v1";

#[derive(Deserialize, Eq, PartialEq)]
pub struct PrepaidPolicy {
    pub schema_version: i32,
    pub policy_version: String,
    pub currency: String,
    #[serde(with = "crate::models::credits::whole")]
    pub buffer_credits: Credits,
    pub effective_at_ms: i64,
    pub revision: i64,
}

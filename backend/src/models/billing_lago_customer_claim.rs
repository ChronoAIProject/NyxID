//! Transient common outbound claim; both writers contend on the same document.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
pub const COLLECTION_NAME: &str = "billing_lago_customer_claims";
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BillingLagoCustomerClaim {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub token: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub claim_until: Option<DateTime<Utc>>,
}

//! Transient retry coordination. No request, caller-supplied key or response body.
use bson::DateTime;
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "api_creation_receipts";

#[derive(Serialize, Deserialize)]
pub struct ApiCreationReceipt {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub actor_user_id: String,
    pub scope: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(default)]
    pub secret_unavailable: bool,
    pub expires_at: DateTime,
}

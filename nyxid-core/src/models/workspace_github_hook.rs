//! An exact callback reference for reconciliation. Never evidence of access.
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "workspace_github_hooks";

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub workspace_id: String,
    pub trigger_id: String,
    pub scope: String,
    pub created_at: bson::DateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_key: Option<String>,
}

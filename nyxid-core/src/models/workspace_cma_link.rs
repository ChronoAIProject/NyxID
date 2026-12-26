//! The last grant observed on an owner write. Never evidence of current access.
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "workspace_cma_links";

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub share_id: String,
    pub grant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    pub granted_at: bson::DateTime,
}

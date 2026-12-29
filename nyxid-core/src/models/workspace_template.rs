//! Sealed workspace templates and owner-scoped share references.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "workspace_templates";

#[derive(Clone, Serialize, Deserialize)]
pub struct Template {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub template_id: String,
    pub generation: i64,
    pub current: bool,
    pub visibility: String,
    pub phase: String,
    // Stable positions in the encrypted vacancy snapshot. The hiring
    // receipt can close distinct positions concurrently without rewriting it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filled: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<TemplateShare>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_revision: Option<String>,
    pub sealed: bson::Binary,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TemplateShare {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
}

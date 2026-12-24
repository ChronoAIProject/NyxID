//! One mutable decision pointer and immutable, separately sealed proposal versions.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "workspace_proposals";

#[derive(Serialize, Deserialize, Clone)]
pub struct Proposal {
    #[serde(rename = "_id")]
    pub id: String,
    pub proposal_id: String,
    pub user_id: String,
    pub conversation_id: String,
    pub turn_id: String,
    pub phase: String,
    pub generation: i64,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<bson::Binary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed: Vec<i32>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub approved_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

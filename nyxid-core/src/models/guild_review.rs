//! A pending organization action. No conversation or execution credential.
use serde::{Deserialize, Serialize};
pub const COLLECTION_NAME: &str = "guild_reviews";

#[derive(Serialize, Deserialize)]
pub struct Review {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub agent_id: String,
    pub workspace_id: String,
    pub run: String,
    pub item: String,
    pub generation: i64,
    /// The immutable record context when an organization renews its publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_generation: Option<i64>,
    pub phase: String,
    pub expires_at: bson::DateTime,
    #[serde(default)]
    pub sealed: Option<bson::Binary>,
    #[serde(default)]
    pub decision: Option<Decision>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Decision {
    pub membership: String,
    pub eligibility: i64,
    pub maintenance: i64,
    pub participant: String,
}

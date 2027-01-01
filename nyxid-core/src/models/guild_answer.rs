//! Agent answer to one addressed revision. No prompt or conversation key.
use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "guild_answers";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalIssue {
    MissingReason,
    TooLong,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    #[serde(
        default,
        skip_serializing_if = "super::guild_share::OwnerKind::is_person"
    )]
    pub owner_kind: super::guild_share::OwnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_hash: Option<String>,
    pub agent_id: String,
    pub runtime_id: String,
    pub workspace_id: String,
    pub remote_id: String,
    pub generation: i64,
    /// The immutable record context when an organization renews its publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_generation: Option<i64>,
    pub ask: String,
    pub revision: i64,
    pub sequence: i64,
    pub created_at: DateTime,
    pub phase: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending_meter: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub credit_wait: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unfunded_turns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_issue: Option<ApprovalIssue>,
    /// Digests of definitively refused routing targets for this revision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_routes: Vec<String>,
    pub epoch: i64,
    /// The last signed stop or resume notice that requires a live check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_check: Option<String>,
    #[serde(default)]
    pub slot_wait: bool,
    #[serde(default)]
    pub admitted_epoch: Option<i64>,
    #[serde(default)]
    pub item: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub deadline: Option<DateTime>,
    #[serde(default)]
    pub turns: Vec<String>,
    #[serde(default)]
    pub starts: Vec<DateTime>,
    #[serde(default)]
    pub sealed: Option<Binary>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

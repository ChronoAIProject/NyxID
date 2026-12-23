//! One personal candidate for a pushed offer. The claim key is the row ID.
//! No Debug implementation. Remote fences and sealed replay bodies stay local.
use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "guild_runs";

#[derive(Serialize, Deserialize, Clone)]
pub struct Run {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub agent_id: String,
    pub generation: i64,
    pub runtime_id: String,
    pub workspace_id: String,
    pub remote_id: String,
    pub item: String,
    pub root: String,
    pub offer: i64,
    pub event_id: String,
    pub sequence: i64,
    pub phase: String,
    pub created_at: DateTime,
    pub epoch: i64,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub sent_at: Option<DateTime>,
    #[serde(default)]
    pub admitted_at: Option<DateTime>,
    #[serde(default)]
    pub response_started: Option<DateTime>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub fence: Option<i64>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub sealed: Option<Binary>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub delivered: Vec<String>,
    #[serde(default)]
    pub taken: Vec<String>,
}

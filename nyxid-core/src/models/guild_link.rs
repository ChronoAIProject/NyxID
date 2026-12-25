//! A private create intent and its exact return address. No Debug or DTO.
use super::assistant_conversation::ChannelOrigin;
use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "guild_links";

#[derive(Clone, Serialize, Deserialize)]
pub struct Parent {
    pub run: String,
    pub item: String,
    pub round: i32,
    pub depth: u32,
    #[serde(default)]
    pub origin_link: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Destination {
    pub origin: ChannelOrigin,
    pub binding_hash: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Delivery {
    pub event: String,
    pub receipt: String,
    pub item: String,
    pub kind: String,
    #[serde(default)]
    pub guidance: Option<String>,
    #[serde(default)]
    pub ask: Option<String>,
    #[serde(default)]
    pub revision: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub turn: Option<String>,
    #[serde(default)]
    pub queued: bool,
    #[serde(default)]
    pub steering: bool,
    #[serde(default)]
    pub boundary_only: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Link {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub workspace_id: String,
    pub remote_id: String,
    pub member_id: String,
    /// Children inherit the beneficiary of their parent across owners.
    #[serde(default)]
    pub originator: Option<String>,
    pub generation: i64,
    pub creator_ref: String,
    pub operation: String,
    pub digest: String,
    pub target: String,
    pub conversation_id: String,
    pub turn_id: String,
    pub credential_id: String,
    pub created_at: DateTime,
    pub phase: String,
    #[serde(default)]
    pub destination: Option<Destination>,
    #[serde(default)]
    pub parent: Option<Parent>,
    /// The resumed workspace turn consumed the exact one-use action card.
    #[serde(default)]
    pub child_card: bool,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub sealed: Option<Binary>,
    #[serde(default)]
    pub item: Option<String>,
    #[serde(default)]
    pub epoch: i64,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub waits: i32,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub pending: Vec<Delivery>,
    #[serde(default)]
    pub in_flight: Option<Delivery>,
    #[serde(default)]
    pub consumed: Vec<String>,
    #[serde(default)]
    pub ack: Vec<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

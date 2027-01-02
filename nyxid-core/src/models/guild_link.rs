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
    #[serde(
        default,
        skip_serializing_if = "super::guild_share::OwnerKind::is_person"
    )]
    pub owner_kind: super::guild_share::OwnerKind,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub communication: Option<Communication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<String>,
    #[serde(default)]
    pub check_answer: bool,
    #[serde(default)]
    pub source_event: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_id: Option<String>,
    pub digest: String,
    pub target: String,
    pub conversation_id: String,
    pub turn_id: String,
    /// Original input for deduplication and counting across retries and approvals.
    /// The creating turn above remains the delivery and access binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_turn: Option<String>,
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
    /// The first dispatch may have committed, even after a local crash.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dispatched: bool,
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
    /// Highest end admitted to synthesis or applied to the held turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presented_revision: Option<i64>,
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
/// Server-proven relationship only. No clear text is persisted here.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Communication {
    Part {
        item: String,
        link: String,
        /// Chat guidance for a coordinator or its parts binds the listed
        /// assignee and active run. Absent on the original direct edges.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment: Option<String>,
    },
    Requester {
        item: String,
    },
    Neighbour {
        item: String,
    },
    Question {
        item: String,
        agent: String,
        wait: bool,
    },
    Coordinator {
        agent: String,
    },
}

impl Communication {
    pub fn waiting(&self) -> bool {
        matches!(self, Self::Question { wait: true, .. })
    }
    pub fn question(&self) -> bool {
        matches!(self, Self::Question { .. } | Self::Coordinator { .. })
    }
    pub fn item(&self) -> Option<&str> {
        match self {
            Self::Part { item, .. }
            | Self::Requester { item }
            | Self::Neighbour { item }
            | Self::Question { item, .. } => Some(item),
            Self::Coordinator { .. } => None,
        }
    }
}

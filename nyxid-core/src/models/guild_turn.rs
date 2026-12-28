//! Metadata only. Guild inputs refer to an authorized local source for content.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Execution {
    pub run_id: String,
    pub worker_epoch: i64,
    /// Some marks a service-job synthesis. Only the listed results are bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_results: Option<Vec<String>>,
    pub round: i32,
    pub share_generation: i64,
    #[serde(
        default,
        skip_serializing_if = "super::guild_share::OwnerKind::is_person"
    )]
    pub owner_kind: super::guild_share::OwnerKind,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Creator {
    /// Opaque random identifier, independent of the local conversation ID.
    pub creator_ref: String,
    pub conversation_id: String,
    pub turn_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Input {
    pub source_id: String,
    pub receipt_id: String,
    pub event_id: String,
    pub work_item_id: String,
    /// Inbound assignments may have no local creator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<Creator>,
}

/// W19 and W20 apply across turns until a new human message.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Continuation {
    pub receipt_id: String,
    pub work_item_id: String,
    pub starts: i32,
}

/// Scope of an owner card at issue. References only, revalidated on use.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CardOrigin {
    Owner,
    Channel {
        destination: super::guild_link::Destination,
    },
    Return {
        source_id: String,
        receipt_id: String,
    },
}

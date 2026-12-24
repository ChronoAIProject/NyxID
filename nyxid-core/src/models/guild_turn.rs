//! Metadata only. Guild inputs refer to an authorized local source for content.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Execution {
    pub run_id: String,
    pub worker_epoch: i64,
    pub round: i32,
    pub share_generation: i64,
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
#[derive(Clone, Serialize, Deserialize)]
pub struct Continuation {
    pub receipt_id: String,
    pub work_item_id: String,
    pub starts: i32,
}

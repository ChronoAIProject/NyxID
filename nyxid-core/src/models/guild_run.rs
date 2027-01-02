//! One candidate for a pushed offer. The claim key is the row ID.
//! No Debug implementation. Remote fences and sealed replay bodies stay local.
use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "guild_runs";

#[derive(Serialize, Deserialize, Clone)]
pub struct SynthesisWait {
    pub epoch: i64,
    pub since: DateTime,
}

/// The final read covers people only. Keep the previous position too,
/// so an intervening comment by a colleague can reach the next turn.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct CommentHead {
    pub item: String,
    pub admitted: Option<String>,
    pub reviewed: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Run {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    #[serde(
        default,
        skip_serializing_if = "super::guild_share::OwnerKind::is_person"
    )]
    pub owner_kind: super::guild_share::OwnerKind,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<String>,
    pub generation: i64,
    /// The immutable record context when an organization renews its publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_generation: Option<i64>,
    /// The original share revision across a new claim of the same interrupted work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_generation: Option<i64>,
    /// Frozen at first admission only if the share permits disclosure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_label: Option<String>,
    pub runtime_id: String,
    pub workspace_id: String,
    pub remote_id: String,
    pub item: String,
    pub root: String,
    /// Only the adjacent work references supplied at claim, never their text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<(String, Option<String>)>,
    #[serde(default)]
    pub live_messages: bool,
    /// Serializes outgoing sends with run closure and tracks work to retire.
    #[serde(default)]
    pub communication_revision: i64,
    pub offer: i64,
    pub event_id: String,
    pub sequence: i64,
    pub phase: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub credit_wait: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_wait_at: Option<DateTime>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub credit_resume: bool,
    pub created_at: DateTime,
    pub epoch: i64,
    /// The last signed stop or resume notice that requires a live check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_check: Option<String>,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub sent_at: Option<DateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<DateTime>,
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
    /// Includes a deliberate omission of the optional model.
    #[serde(default, skip_serializing_if = "is_false")]
    pub submit_fixed: bool,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub round: i32,
    #[serde(default)]
    pub previous_turns: Vec<String>,
    #[serde(default)]
    pub has_children: bool,
    /// Pending personal service watches. References survive watch TTL cleanup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_jobs: Vec<String>,
    /// Queue hint only. A live lease and the owner transaction decide admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis_wait: Option<SynthesisWait>,
    /// The reply format is determined by the claim, never inferred from prose.
    #[serde(default, skip_serializing_if = "is_false")]
    pub expects_values: bool,
    /// Definite refusals of a structured result, separate from open children.
    #[serde(default)]
    pub value_attempt: i32,
    /// The single discovery retry is pending until admission advances round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_check_round: Option<i32>,
    /// Only a definite open_children refusal advances this part of the finish key.
    #[serde(default)]
    pub finish_attempt: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub restart_pause: bool,
    #[serde(default)]
    pub open_children: Option<Vec<String>>,
    /// Missing on a legacy wait. A complete scan can have no open items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_revisions: Option<Vec<(String, i64)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_deadline: Option<DateTime>,
    /// Rejoined while an exact submission was awaiting a reply.
    #[serde(default, skip_serializing_if = "is_false")]
    pub parts_during_finish: bool,
    /// Last end revision counted toward delivery progress for each tracked part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_ends: Vec<(String, i64)>,
    #[serde(default)]
    pub delivered: Vec<String>,
    /// Directed messages presented with a synthesis round, awaiting response.created.
    #[serde(default)]
    pub child_receipts: Vec<(String, String)>,
    #[serde(default)]
    pub taken: Vec<String>,
    #[serde(default)]
    pub creator_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originator_hash: Option<String>,
    /// The encrypted question occupies sealed until the pause is sealed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub question_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_question: Option<String>,
    /// Reference only. Current participation is checked on each read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_topic: Option<String>,
    /// Last comment IDs by item, for this work and its discussion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comment_heads: Vec<CommentHead>,
    #[serde(default)]
    pub parent_hash: Option<String>,
    #[serde(default)]
    pub repeats: u32,
    /// Owner card and durable wake. The run ID is the continuation receipt.
    #[serde(default)]
    pub card: Option<String>,
    /// Selection on the original one-use workspace request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_generation: Option<i64>,
    #[serde(default)]
    pub card_at: Option<DateTime>,
    /// Requests explicitly denied by a person, at most one per prior authorization pause.
    #[serde(default)]
    pub refused_calls: Vec<String>,
    #[serde(default)]
    pub pending_call: Option<String>,
    /// Present only while an action awaits its decision or one-use redemption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_arguments: Option<Binary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_until: Option<DateTime>,
    #[serde(default)]
    pub arguments_too_large: bool,
    #[serde(default)]
    pub approved_call: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_generation: Option<i64>,
    /// An intervening funding wait changes the checkpoint, never the decision receipt.
    #[serde(default)]
    pub approval_receipt: Option<String>,
    /// Expired decisions need a fresh prompt even if the mode now allows the action.
    #[serde(default)]
    pub reconfirm_calls: Vec<String>,
    /// Previous claims whose child links or service jobs moved at a checkpoint.
    /// These turns were metered on their own leases.
    #[serde(default)]
    pub child_turns: Vec<String>,
    #[serde(default)]
    pub answered: bool,
    #[serde(default)]
    pub resume_sent: bool,
    /// Only an echoed checkpoint for this holder can resume a paused thread.
    #[serde(default)]
    pub checkpoint: Option<String>,
    #[serde(default)]
    pub resumed_card: Option<String>,
    #[serde(default)]
    pub earlier_usage: Vec<EarlierUsage>,
    /// The claim delegates spend reporting to another service for the life of this run.
    #[serde(default)]
    pub external_spend_reporter: bool,
}

/// Local meter identity and the totals the workspace already counted.
/// A release before admission can also have reported a preceding balance.
#[derive(Serialize, Deserialize, Clone)]
pub struct EarlierUsage {
    pub conversation_id: Option<String>,
    pub turn_id: Option<String>,
    #[serde(default)]
    pub previous_turns: Vec<String>,
    pub created_at: DateTime,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub spend_micros: u64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

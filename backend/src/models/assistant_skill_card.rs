//! Skill cards (#2331): NyxBot's suggestion of one exact skill pin in the
//! owner's own thread. Cards display work; they never approve, consume an
//! action card, add grants or change the access mode.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::catalog_skill_revision::{SkillPin, SkillReference};

pub const COLLECTION_NAME: &str = "assistant_skill_cards";
/// Cards kept per thread; the oldest inactive cards are evicted first.
pub const MAX_PER_THREAD: u64 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardRole {
    Main,
    Alternative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStatus {
    /// Shown; Start, Add & start and Not now are available.
    Open,
    /// Start was pressed; the run begins with the thread's next turn.
    Starting,
    /// Add & start was chosen; NyxBot attaches the exact pin first.
    Attaching,
    /// A run exists (`run_id`).
    Started,
    Dismissed,
    /// A newer suggestion in the thread took its place.
    Replaced,
    /// The pin changed, was removed or became unreadable; Refresh is offered.
    Stale,
}

impl CardStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Starting => "starting",
            Self::Attaching => "attaching",
            Self::Started => "started",
            Self::Dismissed => "dismissed",
            Self::Replaced => "replaced",
            Self::Stale => "stale",
        }
    }

    /// A start is in flight: at most one per thread (unique partial index).
    pub fn active(self) -> bool {
        matches!(self, Self::Starting | Self::Attaching)
    }
}

/// How the owner chose to start the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartKind {
    Button,
    Reply,
    AddAndStart,
}

/// Why a card left `starting` or `attaching`, or became stale. Fixed codes
/// that clients translate; never skill text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardOutcome {
    /// Stop dropped the queued start.
    Stopped,
    /// The queued start event was lost (evicted or drained elsewhere).
    StartLost,
    /// The flag or the rollout readiness was off when the start was admitted.
    Unavailable,
    /// The agent was destroyed.
    AgentUnavailable,
    /// The turn that was attaching the skill failed.
    TurnFailed,
    /// The turn that was attaching the skill was lost.
    TurnLost,
    PinChanged,
    PinRemoved,
    PinDisabled,
    /// The exact package could not be read or verified.
    Unreadable,
    /// The person no longer has access to the skill.
    AccessLost,
    /// The package no longer yields the outline the card shows.
    OutlineChanged,
    AttachDeclined,
    AttachExpired,
    /// NyxBot ended without attaching the exact pin.
    AttachNotStarted,
    /// NyxBot proposed a different selection; nothing was linked.
    AttachSelectionMismatch,
    /// Attaching failed with an error other than the confirmation.
    AttachFailed,
    /// Another skill run is open in this thread.
    RunOpen,
}

impl CardOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::StartLost => "start_lost",
            Self::Unavailable => "unavailable",
            Self::AgentUnavailable => "agent_unavailable",
            Self::TurnFailed => "turn_failed",
            Self::TurnLost => "turn_lost",
            Self::PinChanged => "pin_changed",
            Self::PinRemoved => "pin_removed",
            Self::PinDisabled => "pin_disabled",
            Self::Unreadable => "unreadable",
            Self::AccessLost => "access_lost",
            Self::OutlineChanged => "outline_changed",
            Self::AttachDeclined => "attach_declined",
            Self::AttachExpired => "attach_expired",
            Self::AttachNotStarted => "attach_not_started",
            Self::AttachSelectionMismatch => "attach_selection_mismatch",
            Self::AttachFailed => "attach_failed",
            Self::RunOpen => "run_open",
        }
    }
}

/// A human skill-card action that admitted a turn: shown to the owner as a
/// translated system line, never as model-facing instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerActionKind {
    Started,
    AttachRequested,
    RefreshRequested,
    Resumed,
    Retried,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerAction {
    pub kind: OwnerActionKind,
    pub card_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// One Approach step as the author wrote it (`skill_outline::OutlineStep`).
/// The kind of owner action a receipt records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    Start,
    Refresh,
    Resume,
    Retry,
}

/// An owner action the server accepted (its transition and owner-action
/// event committed), kept with the card or run it changed so the same
/// idempotency key answers the original outcome whatever has happened to
/// that record since (admission, Stop, an attach failure, a later press).
/// A replay never moves the record or queues another event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionReceipt {
    pub key: String,
    pub kind: ReceiptKind,
    /// The fixed outcome code the action answered.
    pub outcome: String,
}

/// Receipts kept per card or run; the oldest is dropped beyond this.
pub const MAX_RECEIPTS: usize = 8;

/// `receipts` plus `receipt`, keeping the newest [`MAX_RECEIPTS`].
pub fn with_receipt(receipts: &[ActionReceipt], receipt: ActionReceipt) -> Vec<ActionReceipt> {
    let mut kept: Vec<ActionReceipt> = receipts
        .iter()
        .filter(|kept| kept.key != receipt.key)
        .cloned()
        .collect();
    kept.push(receipt);
    let excess = kept.len().saturating_sub(MAX_RECEIPTS);
    kept.drain(..excess);
    kept
}

/// The receipt for `key`, if this record accepted it.
pub fn receipt<'a>(receipts: &'a [ActionReceipt], key: &str) -> Option<&'a ActionReceipt> {
    receipts.iter().find(|receipt| receipt.key == key)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineStep {
    pub id: String,
    pub title: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<SkillPin>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_you: bool,
}

/// The parsed outline of the exact pinned package (`skill_outline::SkillOutline`),
/// kept with the card so history renders it without reading Ornn again.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outline {
    pub overview: String,
    pub steps: Vec<OutlineStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub produces: Option<String>,
}

/// Attach progress for Add & start, recorded by the `set_agent_skills` hook.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachAttempt {
    #[default]
    None,
    /// A call carried a different selection; nothing was linked.
    Mismatch,
    /// A call with the exact selection failed for a reason other than the
    /// owner card.
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantSkillCard {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub conversation_id: String,
    pub agent_id: String,
    /// The turn that proposed the card.
    pub turn_id: String,
    pub proposal_id: String,
    pub role: CardRole,
    pub position: i32,
    /// The exact root and dependency pins (GUID, version, SHA-256).
    pub skill: SkillReference,
    /// The pin was attached and enabled on the agent when proposed.
    pub attached_at_proposal: bool,
    /// The available pin was inherited from the platform at proposal time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherited_pin: bool,
    pub outline: Outline,
    /// NyxBot's one line on why it fits (untrusted, at most 200 characters).
    pub reason: String,
    pub status: CardStatus,
    /// `status.active()`; backs the one-start-per-thread unique index.
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_kind: Option<StartKind>,
    /// The owner-action event that action queued, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_event_id: Option<String>,
    /// Reserved when Start is pressed; the run uses this server-issued ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Add & start: the turn now responsible for attaching the pin (the turn
    /// that carried the action, or the continuation after its owner card).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_turn_id: Option<String>,
    /// Add & start: the owner card raised for attaching exactly this pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_acknowledgement_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_none_attempt")]
    pub attach_attempt: AttachAttempt,
    /// When the sweep re-checks an Add & start (the owner card's expiry).
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub attach_check_at: Option<DateTime<Utc>>,
    /// Refresh was requested and its owner-action event is queued.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refresh_pending: bool,
    /// The owner actions accepted on this card (see [`ActionReceipt`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<ActionReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<CardOutcome>,
    pub revision: i64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

fn is_none_attempt(attempt: &AttachAttempt) -> bool {
    *attempt == AttachAttempt::None
}

/// Identifiers and counts only: never skill text or reasons.
impl std::fmt::Debug for AssistantSkillCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantSkillCard")
            .field("id", &self.id)
            .field("conversation_id", &self.conversation_id)
            .field("agent_id", &self.agent_id)
            .field("skill_id", &self.skill.skill_id)
            .field("version", &self.skill.version)
            .field("status", &self.status)
            .field("steps", &self.outline.steps.len())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_skill_text_or_reason() {
        let card = AssistantSkillCard {
            id: "card".into(),
            user_id: "user".into(),
            conversation_id: "nyxa-1".into(),
            agent_id: "agent".into(),
            turn_id: "turn".into(),
            proposal_id: "proposal".into(),
            role: CardRole::Main,
            position: 0,
            skill: SkillReference {
                source: "ornn".into(),
                skill_id: "skill".into(),
                name: "secret-name".into(),
                version: "1.0".into(),
                sha256: "a".repeat(64),
                dependencies: Vec::new(),
                disabled: false,
            },
            attached_at_proposal: true,
            inherited_pin: false,
            outline: Outline {
                overview: "PRIVATE OVERVIEW".into(),
                steps: vec![OutlineStep {
                    id: "step-1".into(),
                    title: "PRIVATE TITLE".into(),
                    text: "PRIVATE TEXT".into(),
                    uses: None,
                    asks_you: false,
                }],
                needs: Some("PRIVATE NEEDS".into()),
                produces: None,
            },
            reason: "PRIVATE REASON".into(),
            status: CardStatus::Open,
            active: false,
            start_kind: None,
            action_event_id: None,
            run_id: None,
            attach_turn_id: None,
            attach_acknowledgement_id: None,
            attach_attempt: AttachAttempt::None,
            attach_check_at: None,
            refresh_pending: false,
            receipts: Vec::new(),
            outcome: None,
            revision: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let debug = format!("{card:?}");
        for secret in ["PRIVATE", "secret-name"] {
            assert!(!debug.contains(secret), "{debug}");
        }
    }
}

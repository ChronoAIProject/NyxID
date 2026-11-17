//! Skill runs (#2331): the live step checklist of one started skill card.
//! A tick means the agent reported the step done, never proof that an
//! external action succeeded.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::catalog_skill_revision::{SkillPin, SkillReference};

pub const COLLECTION_NAME: &str = "assistant_skill_runs";
/// Runs kept per thread; the oldest finished runs are evicted first.
pub const MAX_PER_THREAD: u64 = 50;
/// Turns remembered per run (newest kept).
pub const MAX_TURN_IDS: usize = 20;
/// Waits remembered per step.
pub const MAX_WAITS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Waiting,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    ToDo,
    Running,
    Waiting,
    Paused,
    Done,
    Skipped,
    Failed,
    Cancelled,
}

impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToDo => "to_do",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Something outside the turn a step waits for. Server-observed waits win
/// over what the agent reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    Acknowledgement,
    Approval,
    ConnectLink,
    /// The agent asked the owner a question.
    Question,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepWait {
    pub kind: WaitKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<DateTime<Utc>>,
    /// The owner allowed it; the step continues the way that wait resumes
    /// (in the follow-on turn for an action card).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allowed: bool,
}

impl StepWait {
    /// A wait NyxID observes (an action card, approval or connect link),
    /// as opposed to a question the agent asked.
    pub fn server(&self) -> bool {
        self.kind != WaitKind::Question
    }

    /// Still holding the step: not yet allowed or completed.
    pub fn pending(&self) -> bool {
        !self.allowed
    }
}

/// Why a step ended without being done: a fixed code plus an existing
/// server reason code where one exists. Never skill text or agent detail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RunStep {
    /// `step-N`, stable within the exact skill version.
    pub id: String,
    /// The author's step title (untrusted, at most 80 characters).
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<SkillPin>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_you: bool,
    pub state: StepState,
    /// The agent's short live line (untrusted, at most 80 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<StepOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<StepWait>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub started_at: Option<DateTime<Utc>>,
    /// When the step last became running, for display only (its elapsed
    /// time); `started_at` keeps the first start for the duplicate fence.
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub running_since: Option<DateTime<Utc>>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<DateTime<Utc>>,
    /// The turn whose chat-app progress line announced this step; one line
    /// per step per turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_turn: Option<String>,
}

impl RunStep {
    /// The wait clients point at: the first one still holding the step.
    pub fn current_wait(&self) -> Option<&StepWait> {
        matches!(self.state, StepState::Waiting | StepState::Paused)
            .then(|| self.waits.iter().find(|wait| wait.pending()))
            .flatten()
    }

    /// A server-observed wait still holds the step: the agent may change only
    /// its detail ("what the server sees wins").
    pub fn server_wait_pending(&self) -> bool {
        self.waits
            .iter()
            .any(|wait| wait.server() && wait.pending())
    }
}

/// A detail update held inside the coalescing window: not yet visible (no
/// revision change), folded into the next visible write or flushed when the
/// window ends.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingDetail {
    pub step_id: String,
    pub text: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeKind {
    Resume,
    Retry,
}

/// The bound turn a Stop asked to stop, recorded in the transaction that
/// cancelled the run while the rest of that turn's cancellation (its
/// execution-permission task, async watches, machine jobs and forced
/// settlement) is outstanding. Everything it drives is keyed to `turn_id`,
/// never re-resolved from the conversation, so a later turn is untouched; a
/// repeated Stop and the maintenance sweep finish it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStop {
    pub turn_id: String,
    /// The machine nodes the turn had used when it was stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machine_node_ids: Vec<String>,
}

/// A queued Resume or Retry, fenced by the owner's idempotency key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumePending {
    pub key: String,
    pub kind: ResumeKind,
    pub event_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantSkillRun {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub conversation_id: String,
    pub agent_id: String,
    pub card_id: String,
    /// The exact root and dependency pins the run follows.
    pub skill: SkillReference,
    pub start_kind: super::assistant_skill_card::StartKind,
    pub state: RunState,
    /// `state.open()` or a queued resume; backs the one-open-run unique index.
    pub open: bool,
    pub steps: Vec<RunStep>,
    /// The live turn allowed to update the run; `None` between turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The turn that started the run.
    pub started_turn_id: String,
    /// Turns the run executed in, newest last (bounded).
    #[serde(default)]
    pub turn_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_pending: Option<ResumePending>,
    /// A Stop's outstanding turn cancellation (see [`TurnStop`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_stop: Option<TurnStop>,
    /// The idempotency key of the last Resume or Retry, kept after it ran so
    /// a repeated press returns the original outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    /// Every Resume and Retry this run accepted, so any of their keys
    /// replays its original outcome (bounded; see `ActionReceipt`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<super::assistant_skill_card::ActionReceipt>,
    /// How many times the run was started (1, plus each Resume or Retry).
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_detail: Option<PendingDetail>,
    /// When a detail last became visible (the coalescing window start).
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub detail_at: Option<DateTime<Utc>>,
    /// The earliest expiry among pending server waits (sweep index).
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub wait_check_at: Option<DateTime<Utc>>,
    /// Increases by one with every visible change; clients keep the highest.
    pub revision: i64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<DateTime<Utc>>,
}

/// Identifiers, states and counts only: never step titles or details.
impl std::fmt::Debug for AssistantSkillRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantSkillRun")
            .field("id", &self.id)
            .field("conversation_id", &self.conversation_id)
            .field("agent_id", &self.agent_id)
            .field("card_id", &self.card_id)
            .field("skill_id", &self.skill.skill_id)
            .field("state", &self.state)
            .field("steps", &self.steps.len())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_titles_or_details() {
        let run = AssistantSkillRun {
            id: "run".into(),
            user_id: "user".into(),
            conversation_id: "nyxa-1".into(),
            agent_id: "agent".into(),
            card_id: "card".into(),
            skill: SkillReference {
                source: "ornn".into(),
                skill_id: "skill".into(),
                name: "secret-name".into(),
                version: "1.0".into(),
                sha256: "a".repeat(64),
                dependencies: Vec::new(),
                disabled: false,
            },
            start_kind: super::super::assistant_skill_card::StartKind::Button,
            state: RunState::Running,
            open: true,
            steps: vec![RunStep {
                id: "step-1".into(),
                title: "PRIVATE TITLE".into(),
                uses: None,
                asks_you: false,
                state: StepState::Running,
                detail: Some("PRIVATE DETAIL".into()),
                outcome: None,
                waits: Vec::new(),
                started_at: None,
                running_since: None,
                ended_at: None,
                progress_turn: None,
            }],
            turn_id: Some("turn".into()),
            started_turn_id: "turn".into(),
            turn_ids: vec!["turn".into()],
            resume_pending: None,
            turn_stop: None,
            action_key: None,
            receipts: Vec::new(),
            attempts: 1,
            pending_detail: None,
            detail_at: None,
            wait_check_at: None,
            revision: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            ended_at: None,
        };
        let debug = format!("{run:?}");
        for secret in ["PRIVATE", "secret-name"] {
            assert!(!debug.contains(secret), "{debug}");
        }
    }
}

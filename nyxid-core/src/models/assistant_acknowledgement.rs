use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "assistant_acknowledgements";

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantAcknowledgement {
    /// Original admitted Meta sources for data-bearing decision continuations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meta_contexts: Vec<super::assistant_conversation::ChannelTurnContext>,
    #[serde(default)]
    pub org_maintain_revision: i64,
    #[serde(default)]
    pub eligibility_revision: i64,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub target_eligibility_revisions: std::collections::BTreeMap<String, i64>,
    /// A relink can require maintenance on the current and the requested specialist.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub org_maintenance_targets: std::collections::BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_execution: Option<super::assistant_conversation::ActivityExecution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_work: Option<super::trigger_run::AutomationWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_task: Option<super::execution_permission::TaskAdmission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_own: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    /// The tool call (turn activity) that raised this card or receipt, so the
    /// transcript can show it on that call. Presentation only; never used to
    /// authorize, consume or retry anything. Absent outside a tracked tool call
    /// and on rows from older replicas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_id: Option<String>,
    #[serde(default)]
    pub authored_skill: Option<AuthoredSkillReview>,
    /// Server-derived pending mutation for an `nyxid__update_schedule` card.
    /// Bound to the automation's authored state digest and exact tool
    /// arguments; never included in `summary`, notifications, push, channels,
    /// groups, audit or logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_update: Option<AutomationUpdateReview>,
    #[serde(rename = "_id")]
    pub id: String,
    pub conversation_id: String,
    pub user_id: String,
    pub api_key_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_agent_id: Option<String>,
    /// Why an action card was raised and how risky the action is, shown on
    /// the card. Absent on permission requests and rows from older replicas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ActionConfirmation>,
    pub kind: String,
    pub service_id: Option<String>,
    pub service_slug: Option<String>,
    pub service_name: Option<String>,
    /// The service is a platform-provided catalog entry (DownstreamService ID)
    /// granted through the key's `allowed_platform_service_ids`.
    #[serde(default)]
    pub platform: bool,
    pub tool_name: Option<String>,
    pub arguments_digest: Option<String>,
    /// Operation permission proposal; IDs and templates only, never call arguments.
    #[serde(default)]
    pub operation_selection: Option<super::agent_operation_scope::OperationSelection>,
    /// Compiled contract the request was raised against. Kept beside the
    /// selection, whose strict schema older replicas still read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_contract_digest: Option<String>,
    #[serde(default)]
    pub skill_selection: Option<super::assistant_agent::SkillSelection>,
    /// Single-root advisory requests keep the exact GUID for NyxBot and
    /// the owner's Details view when the summary only contains a label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_skill_id: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub status: String,
    /// Denial is sticky for the user turn that requested it. A new user turn
    /// may ask again; the model is explicitly instructed not to retry otherwise.
    pub requested_turn_id: Option<String>,
    /// Presentation only; never used to authorize or retry an action.
    #[serde(default)]
    pub creation_turn_id: Option<String>,
    #[serde(default)]
    pub voice_request_id: Option<String>,
    #[serde(default)]
    pub continuation_receipt_id: Option<String>,
    /// Source for workspace tools only. Never an action grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_origin: Option<Box<super::guild_turn::CardOrigin>>,
    #[serde(default)]
    pub trigger_run_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub decided_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
    /// `user` (default) or `orchestrator`: a specialist's permission request is
    /// decided by the owner's NyxBot (or by the owner on the card).
    #[serde(default = "default_decider")]
    pub decider: String,
    /// Bounded excerpt of the text that started the requesting turn, so the
    /// orchestrator can judge the request against what was actually asked.
    #[serde(default)]
    pub request_excerpt: Option<String>,
    /// `user` or `orchestrator` once decided.
    #[serde(default)]
    pub decided_by: Option<String>,
    /// The orchestrator's bounded reason for its decision.
    #[serde(default)]
    pub reason: Option<String>,
    /// A graphical machine-context request. The bounded selection is applied
    /// only after the owner allows this action card.
    #[serde(default)]
    pub machine_context: Option<super::machine_access::HumanContextAction>,
    /// Absent on rows written before the snapshot existed: legacy, unproven,
    /// never NyxBot involvement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<CardRouting>,
}

/// Decisions, expiry and continuation events read this stored value, never
/// the thread's current turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CardRouting {
    /// NyxBot assigned the work from this exact NyxBot thread.
    Assigned { report_to: String },
    /// The work ran in a personal group the owner's NyxBot is a member of.
    GroupWithNyxbot { group_id: String },
    /// NyxBot did not start this work and is not in the room.
    NotInvolved,
}

impl CardRouting {
    pub fn report_to(&self) -> Option<&str> {
        match self {
            Self::Assigned { report_to } => Some(report_to),
            Self::GroupWithNyxbot { .. } | Self::NotInvolved => None,
        }
    }

    pub fn involved(&self) -> bool {
        !matches!(self, Self::NotInvolved)
    }

    /// Projection onto a continuation event (R5-5): always bound; only
    /// `Assigned` names a report target, group and not-involved cards report
    /// nowhere.
    pub fn bind(
        &self,
        event: super::assistant_conversation::AgentEvent,
    ) -> super::assistant_conversation::AgentEvent {
        event.bound_to(self.report_to())
    }
}

/// No routing (a card written before the snapshot existed) leaves the event
/// unbound.
pub fn bind_continuation(
    routing: Option<&CardRouting>,
    event: super::assistant_conversation::AgentEvent,
) -> super::assistant_conversation::AgentEvent {
    match routing {
        Some(routing) => routing.bind(event),
        None => event,
    }
}

/// A workflow-specific owner confirmation floor, independent of access mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MandatoryConfirmation {
    ZohoLarkArchive,
    CmaCreation,
}

/// English summary lines with fixed translation keys and literal substitutions.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardPresentation {
    pub lines: Vec<CardLine>,
    pub identifiers: Vec<String>,
}

impl std::fmt::Debug for CardPresentation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CardPresentation { [REDACTED] }")
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardLine {
    pub template: String,
    pub name: String,
    pub detail: String,
}

/// The server's classification of an action card: its risk class, the
/// owner's access mode when the card was raised, and which policy asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionConfirmation {
    /// For display only. Never part of an execution binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Box<CardPresentation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_label: Option<Box<super::assistant_message::WorkspaceAgentLabel>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mandatory: Option<MandatoryConfirmation>,
    /// Server-derived immutable publication preview, retained with the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_publication: Option<ImagePublicationReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_request: Option<KeyRequestReview>,
    /// Private action-card preview. Keep message bodies out of summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_message: Option<WorkspaceMessageReview>,
    /// Work and questions are separate from the message marker used for continuation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_request: Option<Box<WorkspaceRequestReview>>,
    /// `read`, `change`, `sensitive` or `destructive`.
    pub risk: String,
    /// The effective access mode for the acting agent; absent when only a
    /// policy floor (webhook, machine or login confirmation) asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<super::assistant_settings::AccessMode>,
    /// `access_mode`, `webhook` or `policy`.
    pub reason: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMessageReview {
    pub text: String,
}

impl std::fmt::Debug for WorkspaceMessageReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkspaceMessageReview { [REDACTED] }")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRequestReview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
}

impl std::fmt::Debug for WorkspaceRequestReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkspaceRequestReview { [REDACTED] }")
    }
}

/// Server-resolved labels for the existing action card. No credentials or key IDs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequestReview {
    pub name: String,
    pub services: Vec<KeyServiceReview>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyServiceReview {
    pub name: String,
    pub slug: String,
    pub all_operations: bool,
    pub read_only: bool,
    pub operations: Vec<String>,
    pub has_known_operations: bool,
}

fn default_decider() -> String {
    "user".into()
}

impl std::fmt::Debug for AssistantAcknowledgement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AssistantAcknowledgement { [REDACTED] }")
    }
}

/// Metadata only; content is read from the encrypted review proposal by humans.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredSkillReview {
    pub agent_id: String,
    pub proposal_id: String,
    pub revision: i64,
    pub skills_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImagePublicationReview {
    #[serde(default)]
    pub company_url: Option<String>,
    pub draft_id: String,
    pub company: String,
    pub caption: String,
    pub attachment_id: String,
    pub conversation_id: String,
    pub content_type: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationReviewSchedule {
    pub kind: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<super::trigger_schedule::IntervalUnit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_seconds: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutomationReviewDeliverTo {
    Thread,
    Notification,
    Chat {
        chat_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        platform: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationReviewState {
    pub label: String,
    pub status: super::trigger::TriggerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<AutomationReviewSchedule>,
    pub overlap: super::trigger_schedule::OverlapPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_policy: Option<super::trigger_schedule::ThreadPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_to: Option<AutomationReviewDeliverTo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_policy: Option<super::trigger_schedule::ConfirmationPolicy>,
}

impl std::fmt::Debug for AutomationReviewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationReviewState")
            .field("label", &self.label)
            .field("status", &self.status)
            .field("schedule", &self.schedule)
            .field("overlap", &self.overlap)
            .field("agent_id", &self.agent_id)
            .field("thread_policy", &self.thread_policy)
            .field(
                "instruction",
                &self
                    .instruction
                    .as_ref()
                    .map(|value| crate::redaction::RedactedLen(value.len())),
            )
            .field("deliver_to", &self.deliver_to)
            .field("confirmation_policy", &self.confirmation_policy)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationUpdateReview {
    pub trigger_id: String,
    pub source: super::trigger_schedule::TriggerSource,
    pub base_state_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_agent_id: Option<String>,
    #[serde(default)]
    pub changed_fields: Vec<String>,
    #[serde(default)]
    pub unchanged_fields: Vec<String>,
    pub current: AutomationReviewState,
    pub proposed: AutomationReviewState,
}

impl std::fmt::Debug for AutomationUpdateReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationUpdateReview")
            .field("trigger_id", &self.trigger_id)
            .field("source", &self.source)
            .field("changed_fields", &self.changed_fields)
            .field("unchanged_fields", &self.unchanged_fields)
            .field("current", &self.current)
            .field("proposed", &self.proposed)
            .finish_non_exhaustive()
    }
}

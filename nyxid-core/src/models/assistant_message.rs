use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "assistant_messages";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageAuthor {
    Owner,
    Guest,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// Irreversible supplemental result attempts, scoped to this settled reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supplemental_result_claims: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_work: Option<super::trigger_run::AutomationWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_task: Option<super::execution_permission::TaskAdmission>,
    #[serde(default)]
    pub delegated_images: super::assistant_delegated_image::DelegatedImages,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_queue_notice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_event_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_pending: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_bound: Option<super::assistant_channel_media::MediaBound>,
    /// Metadata-only handoff to manager delivery, including fresh event replies.
    #[serde(default)]
    pub platform_delivery_recovery_queued: bool,
    #[serde(default)]
    pub platform_reply: Option<super::assistant_conversation::PlatformReplyRouting>,
    /// Retained after settlement for exact transport delivery and recovery.
    #[serde(default)]
    pub platform_origin: Option<super::assistant_conversation::PlatformTurnOrigin>,
    #[serde(default)]
    pub author: Option<MessageAuthor>,
    /// Guidance delivered to an existing response, never a new instruction turn.
    #[serde(default)]
    pub steering: Option<Box<Steering>>,
    #[serde(default)]
    pub voice: Option<VoiceTranscript>,
    /// Voice input is visible in history but is not execution context until claimed.
    #[serde(default)]
    pub execution_pending: bool,
    #[serde(rename = "_id")]
    pub id: String,
    pub conversation_id: String,
    pub user_id: String,
    pub seq: i64,
    pub turn_id: String,
    pub role: String,
    pub text: String,
    pub status: String,
    pub error_code: Option<String>,
    /// Sanitized upstream code retained separately from the stable NyxID class.
    #[serde(default)]
    pub upstream_error_code: Option<String>,
    /// Metadata-only failure diagnostics; never contains prompt or credential data.
    #[serde(default)]
    pub error_detail: Option<AssistantErrorDetail>,
    #[serde(default)]
    pub turn_metadata: Option<TurnMetadata>,
    /// Specialist identity for bounded access-denial notices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specialist_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    /// Tool calls observed during the turn that produced this reply (assistant rows only).
    #[serde(default)]
    pub activities: Vec<super::assistant_conversation::TurnActivity>,
    #[serde(default)]
    pub activity_total: i64,
    /// Images tools returned during the turn that produced this reply.
    #[serde(default)]
    pub attachments: Vec<super::assistant_conversation::TurnAttachment>,
    /// What started the turn this message belongs to. Authorship is separate:
    /// owner retry requires an explicitly owner-authored user input.
    #[serde(default)]
    pub origin: Option<super::assistant_conversation::TurnOrigin>,
    /// A user message written in a chat app: its platform.
    #[serde(default)]
    pub via: Option<String>,
    /// Failed turn this turn retries, on its user input and assistant reply.
    #[serde(default)]
    pub retry_of: Option<String>,
    /// A failed reply can be consumed by one retry only. Stored on the source
    /// reply in the same transaction that claims its successor turn.
    #[serde(default)]
    pub retry_claimed_by: Option<String>,
    /// None means a legacy turn whose bounded activity list is insufficient
    /// evidence for automatic recovery.
    #[serde(default)]
    pub activity_count: Option<i64>,
    /// Owner decision that caused this browser continuation turn.
    #[serde(default)]
    pub continuation_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_to: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantErrorDetail {
    #[serde(default)]
    pub attempts: Option<u32>,
    #[serde(default)]
    pub capacity_wait_ms: Option<u64>,
    pub stage: String,
    pub http_status: Option<u16>,
    pub upstream_request_id: Option<String>,
    pub response_id: Option<String>,
    pub continuations: u32,
    pub turn_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub occurred_at: DateTime<Utc>,
}

impl std::fmt::Debug for AssistantMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantMessage")
            .field("id", &self.id)
            .field("role", &self.role)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct VoiceFragment {
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct VoiceTranscript {
    #[serde(default)]
    pub fragments: Vec<VoiceFragment>,
    pub session_id: String,
    pub segment_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub sealed: bool,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    pub delivery: String,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub backend_message_id: Option<String>,
}

/// Durable delivery receipt. Text stays on its transcript row, never in Debug.
#[derive(Clone, Serialize, Deserialize)]
pub struct Steering {
    #[serde(default)]
    pub finalized: bool,
    pub client_request_id: String,
    pub response_id: String,
    pub session_id: String,
    /// `applied`, `may_not_have_applied`, or `refused`.
    pub outcome: String,
    pub code: Option<String>,
    pub http_status: u16,
}

/// A server-rendered agent name in a card or event. The byte range refers to
/// the original UTF-8 text. Resolve the owner on read, never snapshot a name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceAgentLabel {
    pub workspace: String,
    pub member: Option<String>,
    pub start: u32,
    pub end: u32,
}

/// Display data for an owner's private event. No delivery or membership identifiers.
#[derive(Clone, Serialize, Deserialize)]
pub struct WorkspaceAskNotice {
    pub workspace: String,
    pub item: Option<String>,
    pub ask: String,
    pub count: u32,
    pub kind: String,
    pub sender: String,
    pub title: String,
    pub question: String,
    pub shortened: bool,
    pub sender_fallback: bool,
    pub title_fallback: bool,
}

impl std::fmt::Debug for WorkspaceAskNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceAskNotice").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TurnMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ask: Option<Box<WorkspaceAskNotice>>,
    /// Original addressed post for an action approved in a later group turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_labels: Vec<WorkspaceAgentLabel>,
    /// Issued by the server, independent of the bounded tool activity tail.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_links: Vec<super::assistant_conversation::HostedConnectReference>,
    /// Exact settled source of this desktop hand-back event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_handoff_turn_id: Option<String>,
    /// Fixed first-party channel guidance, frozen before reply planning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_credit_notice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_handoff: Option<Box<super::assistant_conversation::MachineHandoff>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy_notice: Option<String>,
    /// Parallel to the transcript's notices when the batch includes a channel setup event.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_bot_notices: Vec<Option<Box<super::assistant_conversation::ChannelBotNotice>>>,
    #[serde(
        default,
        skip_serializing_if = "super::org_membership::is_initial_revision"
    )]
    pub eligibility_revision: i64,
    /// One entry per represented channel source, keyed by its accepted event ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub channel_text_completeness:
        std::collections::BTreeMap<String, super::channel_message::TextCompleteness>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continued_after_restart: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_link_publication: Option<VoiceLinkPublication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links_in_chat: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_recovery_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_delivery: Option<super::generated_artifact::SavedOutcome>,
    /// Server-observed business-system success; missing legacy rows are not evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkEvidence>,
    #[serde(default)]
    pub timing: Option<TurnTiming>,
    /// Metadata-only explanation of a failed turn. Legacy failures can omit it.
    #[serde(default)]
    pub failure_reason: Option<Box<TurnFailureReason>>,
    #[serde(default)]
    pub channel_delivery: Option<ChannelDelivery>,
    pub attempts: Option<u32>,
    pub capacity_wait_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoiceLinkPublication {
    pub conversation_id: String,
    pub turn_id: String,
    pub links_in_chat: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnFailureReason {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_setup_step: Option<GuestSetupStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_route: Option<Box<super::assistant_conversation::ModelRouteDiagnostic>>,
    pub source: String,
    pub stage: String,
    pub code: String,
    pub http_status: Option<u16>,
    pub nyxid_error_code: Option<u32>,
}

impl TurnFailureReason {
    pub fn new(source: &'static str, stage: &str, code: &str, http_status: Option<u16>) -> Self {
        Self {
            source: source.into(),
            stage: stage.into(),
            code: code.into(),
            http_status,
            nyxid_error_code: None,
            model_route: None,
            guest_setup_step: None,
        }
    }
}

/// Bounded internal setup location; never an upstream error or payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestSetupStep {
    Capacity,
    OrgAccess,
    AgentAccess,
    TurnAdmission,
    CredentialLoad,
    ModelExecution,
    RouteValidation,
    LeaseExpired,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelDelivery {
    pub status: String,
    pub heard_prefix_chars: Option<i64>,
    pub heard_prefix_matches_sent: bool,
}

/// Metadata only. Durations sum per-call wall time (parallel calls may overlap).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnTiming {
    pub queue_wait_ms: u64,
    pub admission_wait_ms: u64,
    pub first_output_ms: Option<u64>,
    pub model_ms: u64,
    pub tool_ms: u64,
    pub model_calls: u64,
    pub tool_calls: u64,
    pub total_ms: u64,
}

/// Analytics evidence only; no connection identifiers, arguments or message text.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorkEvidence {
    /// Shared by all copies of a settled turn, including delayed voice delivery.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub settled_at: Option<DateTime<Utc>>,
    pub owner_id: String,
    pub source: String,
    pub business_system_success: bool,
    #[serde(default)]
    pub trigger_run_id: Option<String>,
}

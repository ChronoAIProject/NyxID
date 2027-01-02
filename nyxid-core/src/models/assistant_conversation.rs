use super::platform_entry_projection::{
    StoredEntryIdentity, StoredSenderIdentity, checked_identity_record, same_version,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "assistant_conversations";

/// Retired Ask/Full choice. Every chat now runs with Full access; the field
/// stays readable so legacy rows deserialize and are upgraded on their next turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    #[default]
    Ask,
    Full,
}

/// The kind of agent a conversation thread belongs to. NyxBot threads act
/// with Full access; specialist threads act with their agent's grants. Rows
/// written before agents existed deserialize as NyxBot threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentRole {
    #[default]
    Orchestrator,
    Subagent,
}

/// Who started a turn. Only NyxBot- and event-started specialist turns report
/// back to NyxBot when they settle; a user's direct chat does not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnOrigin {
    #[default]
    User,
    Orchestrator,
    Event,
    Channel,
    /// A group chat addressed this member (a user message or another member's
    /// @mention). Its reply is posted to the group.
    Group,
    /// Owner-authorized automation, with its own run budget.
    Trigger,
}

/// Display-only identity for a channel setup notice. Kept out of model input.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChannelBotNotice {
    pub kind: String,
    pub platform: String,
    pub bot_label: Option<String>,
    pub bot_username: Option<String>,
    pub agent: Option<String>,
}

impl std::fmt::Debug for ChannelBotNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChannelBotNotice([REDACTED])")
    }
}

/// A server-authored wake-up item waiting for the agent's next event turn.
/// `text` is NyxID-authored and bounded; it never carries secrets.
#[derive(Clone, Serialize, Deserialize)]
pub struct AgentEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_bot: Option<Box<ChannelBotNotice>>,
    /// Producer's authority for a delegated result. A personal producer records the actor as owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_owner_id: Option<String>,
    #[serde(default)]
    pub source_org_use_revision: i64,
    #[serde(default)]
    pub source_eligibility_revision: i64,
    #[serde(flatten)]
    pub member_use: super::org_membership::MemberUse,
    /// Extended, JSON-quoted channel notice. Older readers receive an explicitly
    /// marked excerpt in `text` within their existing event-rendering budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_message: Option<String>,
    /// Metadata-only continuation; rendered inside the consuming admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<super::assistant_wake::WakeReference>,
    /// A return or live message. Its authorized source holds the content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_input: Option<Box<super::guild_turn::Input>>,
    /// Server-verified channel provenance, bound individually to accepted sources.
    /// Reply-recipient joins do not contribute provenance to an existing turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_contexts: Vec<ChannelTurnContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_work: Option<super::trigger_run::AutomationWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_task: Option<super::execution_permission::TaskAdmission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_result: Option<super::assistant_delegated_image::Assignment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_event_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_declared: Option<usize>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub media_sent_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    pub id: String,
    /// `subagent_settled`, `permission_requested`, `permission_decided`, `skill_request_allowed`,
    /// `permission_expired`, `message`.
    pub kind: String,
    pub text: String,
    /// Specialist agent the event concerns, when any.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// A queued chat message: its question key (see `question_key`), so the
    /// same question is not queued twice.
    #[serde(default)]
    pub question_key: Option<String>,
    /// A queued chat message: the chats that asked it, which get the answer
    /// of the turn that drains it.
    #[serde(default)]
    pub reply_to: Vec<ChannelOrigin>,
    /// Original accepted channel events. Delivery capabilities live encrypted there.
    #[serde(default)]
    pub source_event_ids: Vec<String>,
    /// The producer proved `report_to` from a validated source (the causing
    /// turn's snapshot, a card's stored routing, or a carrier with validated
    /// provenance). Unbound (legacy) events never create NyxBot involvement.
    #[serde(default)]
    pub bound: bool,
    #[serde(default)]
    pub report_to: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelTurnContext {
    /// Native identifiers captured from the exact verified inbound source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message: Option<ChannelSourceMessage>,
    /// Exact earlier-bound channel uploads; private input metadata, never rendered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_attachment_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_guest: Option<super::channel_guest_access::GuestTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_grant: Option<super::channel_meta::GrantRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_completeness: Option<super::channel_message::TextCompleteness>,
    /// Exact server-validated organization source, retained independently of
    /// mutable reply preferences and revalidated before rendering model input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_origin: Option<Box<ChannelOrigin>>,
    /// Stable, keyed, bot-scoped opaque sender identifier (`sender_<24 hex>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub conversation_label: Option<String>,
    #[serde(default)]
    pub followed: bool,
    pub source_event_id: String,
    pub channel_id: String,
    pub channel_bot_id: String,
    pub conversation_kind: String,
    pub sender_kind: super::channel_thread::ThreadSenderKind,
    pub guest: bool,
    pub original_message: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChannelSourceMessage {
    #[serde(default)]
    pub platform_message_id: String,
    #[serde(default)]
    pub platform_chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_thread_id: Option<String>,
}

impl std::fmt::Debug for ChannelSourceMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChannelSourceMessage([REDACTED])")
    }
}

impl std::fmt::Debug for AgentEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AgentEvent([REDACTED])")
    }
}

impl AgentEvent {
    pub fn set_source_member_use(&mut self, revision: super::org_membership::MemberUse) {
        self.source_org_use_revision = revision.org_use_revision;
        self.source_eligibility_revision = revision.eligibility_revision;
    }

    /// Carry the server-proven owner invocation family.
    pub fn for_invocation(mut self, id: Option<&str>) -> Self {
        self.invocation_id = id.map(str::to_owned);
        self
    }
    /// Mark the event as proved from a validated source. `None` means the
    /// causing work was proven not to report to NyxBot (new owner work).
    pub fn bound_to(mut self, report_to: Option<&str>) -> Self {
        self.bound = true;
        self.report_to = report_to.map(str::to_owned);
        self
    }
}

/// First validated report-snapshot format on delayed carriers (async
/// operations, watches, machine jobs). 0 or absent is legacy and unproven;
/// unknown versions fail closed.
pub const REPORT_PROVENANCE_V1: u8 = 1;

pub fn carried_report_to(report_to: Option<&str>, provenance: u8) -> Option<String> {
    if provenance == REPORT_PROVENANCE_V1 {
        report_to.map(str::to_owned)
    } else {
        None
    }
}

/// The external channel a conversation answers, when it was started by a
/// channel bot through the Agent Event Gateway. Identifiers only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelOrigin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_execution: Option<Box<super::org_channel::Execution>>,
    /// Original native provider event for asynchronous updates; never a capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_event_id: Option<String>,
    #[serde(default)]
    pub thread: Option<Box<super::channel_thread_follow::ThreadTurnBinding>>,
    /// The NyxBot channel (`nyxbot_channels._id`).
    pub nyxbot_channel_id: String,
    /// The chat partition (`nyxbot_threads.partition`): a gateway conversation
    /// ID, or a digest of a direct chat and sender. Opaque.
    pub partition: String,
    /// Canonical platform, e.g. `telegram`.
    pub platform: String,
}

checked_identity_record! {
/// Stable ownership of a personal manager thread. Retained after transport
/// unlink so the owner can continue the thread in NyxID.

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PlatformThread, RawPlatformThread {
    pub platform: String,
    pub profile_id: String,
    pub manager_bot_id: String,
    #[serde(flatten)]
    pub entry: StoredEntryIdentity,
    pub binding_id: String,
    pub binding_generation: i64,
    pub user_id: String,
    pub nyxbot_agent_id: String,
}
|record| record.platform == super::platform_entry_projection::entry_platform(&record.entry)
    && super::platform_entry_projection::entry_matches(&record.entry, &record.manager_bot_id)
}

/// An event receives fresh admission; it never reuses an ingress receipt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlatformOriginSource {
    Ingress {
        receipt_id: String,
        claim_id: String,
    },
    ThreadEvent {
        admission_id: String,
    },
}

checked_identity_record! {
/// Exact server-authored execution and delivery proof. Never accepted from an
/// owner request or projected wholesale into an HTTP response.

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PlatformTurnOrigin, RawPlatformTurnOrigin {
    pub thread: PlatformThread,
    pub manager_authority_epoch: i64,
    pub personal_control_revision: i64,
    #[serde(flatten, with = "super::platform_entry_projection::ingress_sender")]
    pub sender: StoredSenderIdentity,
    pub source: PlatformOriginSource,
}
|record| same_version(&record.thread.entry, &record.sender, None)
}

/// Delivery authority is independent of a later continuation's execution.
/// Web-only watches must not acquire a destination from a newer link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlatformReplyRouting {
    WebOnly,
    Captured {
        origin: Box<PlatformTurnOrigin>,
        turn_id: String,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        expires_at: DateTime<Utc>,
    },
}

impl std::fmt::Debug for PlatformThread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformThread")
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PlatformTurnOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformTurnOrigin").finish_non_exhaustive()
    }
}

/// Metadata-only outcome of one service tool call.
/// Never carries credentials, assertions, headers, arguments, URLs, or response bodies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceToolOutcome {
    /// Closed stage string written through `ServiceToolStage::as_str()`.
    pub stage: String,
    /// Exact downstream HTTP status when a wire status line was received.
    /// Always `None` for pre-dispatch refusals and no-response transport errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downstream_status: Option<u16>,
    /// Closed, server-owned safe error code (never arbitrary provider body text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Published operation name (`endpoint.name`, or `"request"` for generic proxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// Exact `UserService._id` when visible to this caller; always omitted on guest turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityClass {
    Read,
    Change,
}

/// One tool call made with the chat's key during a live turn. Metadata only:
/// the label is a tool identifier, never arguments, results, or secrets.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnActivity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_class: Option<ActivityClass>,
    /// Trusted decision linkage, never execution authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ActivityDecision>,
    #[serde(default)]
    pub machine: Option<Box<super::machine_receipt::MachineReceipt>>,
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub digest: Option<String>,
    /// Legacy normalized native identity, consumed by older Retry readers.
    #[serde(default)]
    pub retry_identity: Option<String>,
    /// Decoded business identity; v2 preserves literal provider types.
    #[serde(default)]
    pub business_identity: Option<String>,
    /// `running`, `completed`, or `error`.
    pub status: String,
    #[serde(default)]
    pub failure: Option<ActivityFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_outcome: Option<ServiceToolOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_recovery: Option<MemoryRecovery>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub started_at: DateTime<Utc>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub ended_at: Option<DateTime<Utc>>,
}

impl TurnActivity {
    pub fn completed(&self) -> bool {
        self.decision
            .as_ref()
            .map_or(self.status == "completed", |d| d.state == "completed")
    }

    pub fn unfinished(&self) -> bool {
        self.status == "running" || self.ended_at.is_none()
    }
}

/// Content-free linkage between a rejected memory write and one recovery part.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MemoryRecovery {
    pub failed_activity_id: String,
    pub part: u8,
    pub total: u8,
    /// Native write evidence. A turn can settle while an activity is still running.
    #[serde(default)]
    pub committed: bool,
    /// Retain the claim for deduplication when history can only show an independent save.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlinked: bool,
}

/// Additive strings keep old replicas readable. State is refreshed from the
/// exact live card/effect receipt, never inferred from a successful turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityDecision {
    pub kind: String,
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub executing: bool,
}

/// Exact execution consuming a decision. No arguments or provider result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityExecution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Box<super::machine_receipt::MachineReceipt>>,
    pub conversation_id: String,
    pub turn_id: String,
    pub activity_id: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityFailure {
    #[serde(flatten)]
    pub classification: ToolFailure,
    /// Fixed provider diagnostic text, with all request and response values removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_detail: Option<String>,
}

impl std::ops::Deref for ActivityFailure {
    type Target = ToolFailure;

    fn deref(&self) -> &ToolFailure {
        &self.classification
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolFailure {
    pub kind: String,
    /// Closed native diagnostic code only; never tool text or arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

/// Metadata for a file a tool returned during a turn; the bytes live in
/// `assistant_attachments`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnAttachment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf: Option<super::assistant_upload::PdfCoverage>,
    #[serde(default, flatten)]
    pub artifact: super::generated_artifact::Metadata,

    /// Whether this tool image may accompany a reply sent to a channel chat.
    #[serde(default)]
    pub chat_delivery: Option<bool>,
    #[serde(default)]
    pub image_input: Option<String>,
    /// Bounded image-delivery reason; older readers retain the ordinary status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_input_reason: Option<String>,
    /// None preserves legacy automatic inspection. False requests display only.
    #[serde(default)]
    pub image_inspection: Option<bool>,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub pages: Option<usize>,
    pub id: String,
    pub content_type: String,
    pub size: i64,
    /// A tool identifier for images or a sanitized display filename for tool files.
    pub label: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolProgress {
    pub started: i64,
    pub calls: i64,
    pub digest: String,
}

/// Modern matching keeps literal provider types separate from historical hashes.
/// The parallel retry_digests remains available to older readers during rollout.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RetryMatch {
    pub identities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    pub historical_digests: Vec<String>,
    pub historical_provider_tools: Vec<String>,
    #[serde(default)]
    pub historical_native_tools: Vec<String>,
    /// Generic historical labels also require review for native writes.
    pub provider_review_required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRouteDiagnostic {
    pub reason: String,
    #[serde(default)]
    pub unknown_fields: Vec<String>,
    #[serde(default)]
    pub attempt_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRefusal {
    #[serde(default)]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub error_code: Option<u32>,
    pub code: String,
    pub attempt_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelStreamFault {
    pub kind: String,
    pub attempt_id: String,
    pub attributable: bool,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineWorkerInstance {
    pub id: String,
    #[serde(default)]
    pub hostname: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StreamReply {
    /// Actual producing request; absence is the retained foreground expectation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_key: Option<String>,
    /// Exact retained permission identity; absent on ordinary/historical streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<SubscriberCheckpoint>,
    pub message_id: String,
    pub block_id: String,
    pub cursor: i64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubscriberCheckpoint {
    pub window_key: String,
    pub response_id: String,
    pub sequence: u64,
    pub window_text: String,
    /// UTF-8 byte boundaries in window_text order.
    /// Absent on legacy checkpoints and when redaction changed the boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_lengths: Option<Vec<OutputPartLength>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputPartLength {
    pub output_index: u64,
    pub content_index: u64,
    pub bytes: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_snapshot: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackgroundRefusal {
    pub window_key: String,
    pub status: u16,
    pub code: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MachineHandoff {
    pub machine: String,
    pub requested: bool,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub requested_at: DateTime<Utc>,
}

impl std::fmt::Debug for MachineHandoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachineHandoff")
            .field("requested", &self.requested)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveTurn {
    /// Authenticated first-party human origin. Older and internally started
    /// turns carry no evidence for a personal CMA decision.
    #[serde(default)]
    pub first_party_owner: bool,
    /// Hosted links issued during this turn, retained independently of activity eviction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_links: Vec<HostedConnectReference>,
    /// Personal supervisor source captured transactionally at delegation admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_source: Option<Box<super::approval_request::SupervisorSource>>,
    /// Irreversible exact-effect send markers for this delegated turn only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supervisor_sends: Vec<String>,
    /// Server-authored scope survives event drift and an authorized foreground downgrade.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub execution_permission_resume: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_refusal: Option<BackgroundRefusal>,
    /// Durable provisional unsent IDs, retained across a later batch expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_local_retirements: Option<Vec<String>>,
    /// Only an observed, fenced whole-batch expiry makes delivery exclusive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub execution_local_only: bool,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_task_source: Option<super::assistant_group_task::ProposalSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_guest: Option<super::channel_guest_access::GuestTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_eligibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_offer: Option<RestartOffer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_admission: Option<Box<RestartAdmission>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_attempt: Option<ExecutionAttempt>,
    /// This personal crew reply and its hand-offs commit with engine settlement.
    /// Old turns retain the legacy callback path until they have settled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group_reply_in_settlement: bool,
    /// Server-created binding for the paired platform-model bridge; never bearer authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_model_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_work: Option<super::trigger_run::AutomationWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_watch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_task: Option<super::execution_permission::TaskAdmission>,
    /// Authenticated source of this turn only; never inherited from reply routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_context: Option<ChannelTurnContext>,
    #[serde(default)]
    pub business_system_success: bool,
    #[serde(default)]
    pub delegated_images: super::assistant_delegated_image::DelegatedImages,
    #[serde(default)]
    pub timing: super::assistant_message::TurnTiming,
    #[serde(default)]
    pub collaboration: Option<super::assistant_group_collaboration::ExecutionBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    /// Bounded resource handles issued in this turn.
    #[serde(default)]
    pub resource_refs: Vec<String>,
    /// Safe text already emitted to subscribers; removed with the turn at settlement.
    #[serde(default)]
    pub reply: Option<StreamReply>,
    /// Process incarnation that claimed execution; absent on older replicas' turns.
    #[serde(default)]
    pub worker_instance: Option<EngineWorkerInstance>,
    #[serde(default)]
    pub model_attempt_id: Option<String>,
    #[serde(default)]
    pub model_requests_active: u32,
    #[serde(default)]
    pub model_attribution_uncertain: bool,
    #[serde(default)]
    pub model_refusal: Option<ModelRefusal>,
    #[serde(default)]
    pub model_route_diagnostic: Option<ModelRouteDiagnostic>,
    #[serde(default)]
    pub model_stream_fault: Option<ModelStreamFault>,
    #[serde(default)]
    pub model_stream_cancellation: Option<ModelStreamFault>,
    #[serde(default)]
    pub waiting_for_capacity: bool,
    /// NyxID-authored display note only; never a transcript/model message.
    #[serde(default)]
    pub capacity_wait_note_origin: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub engine_request_started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub engine_attempts: u32,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub capacity_wait_started_at: Option<DateTime<Utc>>,
    /// Accumulated completed admission waits; excludes execution between requests.
    #[serde(default)]
    pub capacity_wait_ms: u64,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub capacity_wait_deadline: Option<DateTime<Utc>>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub capacity_accepted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub capacity_notice_claimed: bool,
    #[serde(default)]
    pub external_check_started: bool,
    #[serde(default)]
    pub checking_notice_claimed: bool,
    #[serde(default)]
    pub platform_reply: Option<PlatformReplyRouting>,
    /// One platform worker may execute an admitted turn. A lost worker is
    /// settled by orphan recovery; its execution claim is never reopened.
    #[serde(default)]
    pub execution_started: bool,
    #[serde(default)]
    pub machine_scopes: Vec<MachineTurnScope>,
    #[serde(default)]
    pub platform_origin: Option<PlatformTurnOrigin>,
    #[serde(default)]
    pub channel_adapter_origin: Option<super::channel_adapter::TurnAuthority>,
    /// The failed turn this turn retries (owner Retry only).
    #[serde(default)]
    pub retry_of: Option<String>,
    /// New turns count every dispatched tool call, including entries evicted
    /// from the bounded activity display. Absent on legacy turns.
    #[serde(default)]
    pub activity_count: Option<i64>,
    /// Canonical call digests the retried turn completed. A repeated call
    /// with the same tool and arguments is refused (`retry_duplicate_action`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_digests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_match: Option<RetryMatch>,
    /// The running response, not the previous committed response head.
    #[serde(default)]
    pub running_response: Option<Box<RunningResponse>>,
    /// Server-only event binding for durable channel answer delivery.
    #[serde(default)]
    pub channel_event_id: Option<String>,
    #[serde(default)]
    pub initiating_message_seq: Option<i64>,
    #[serde(default)]
    pub voice_request_id: Option<String>,
    /// Nodes admitted by this turn; Stop uses the durable list across replicas.
    #[serde(default)]
    pub machine_node_ids: Vec<String>,
    #[serde(default)]
    pub continuations: u32,
    #[serde(default)]
    pub activity_total: i64,
    /// Rolling hashes only; never persist tool arguments or results. Reset per continuation.
    #[serde(default)]
    pub tool_progress: ToolProgress,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// A turn admitted while its owner's running replies were at their limit:
    /// when it started waiting and when it gives up. Cleared once it runs.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub queued_at: Option<DateTime<Utc>>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub queue_deadline: Option<DateTime<Utc>>,
    /// Worker liveness marker. Absent on turns written before heartbeat support.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub heartbeat_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub trigger_run_id: Option<String>,
    /// Guild execution uses the existing trigger origin without a scheduler run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild: Option<Box<super::guild_turn::Execution>>,
    /// Organization calls with uncertain effects, independent of display history.
    /// An empty list confirms tracking. Older turns may have no list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_actions: Option<Vec<String>>,
    /// Specialist threads: the NyxBot thread this turn reports to, decided
    /// once at admission; ambiguity resolves to `None`.
    #[serde(default)]
    pub report_to: Option<String>,
    /// Group turns: the owner's NyxBot was a member of this personal group at
    /// admission (org groups: never).
    #[serde(default)]
    pub with_nyxbot: bool,
    /// Confirmation continuation claims ignore the original run grace deadline.
    #[serde(default)]
    pub trigger_continuation: bool,
    /// Owner notification flag at admission. Group/trigger turns defer this
    /// check until a card is raised; their public producer owns settlement.
    #[serde(default)]
    pub notifications_enabled: Option<bool>,
    pub turn_id: String,
    #[serde(default)]
    pub origin: TurnOrigin,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub stop_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_handoff: Option<Box<MachineHandoff>>,
    /// Bounded, oldest first; the newest entries are retained.
    #[serde(default)]
    pub activities: Vec<TurnActivity>,
    /// Bounded metadata: up to eight tool images and eight tool files can
    /// coexist; other attachment origins retain their own admission limits.
    #[serde(default)]
    pub attachments: Vec<TurnAttachment>,
    /// Wake-up events drained into this turn (rendered into its instructions).
    #[serde(default)]
    pub events: Vec<AgentEvent>,
    /// NyxID-authored context for this turn only, e.g. a channel sender's
    /// verified identity. Bounded; never secrets.
    #[serde(default)]
    pub note: Option<String>,
    /// The question this turn answers: a digest of its normalized text (so a
    /// repeat is recognized) and a short excerpt (so the agent's other threads
    /// know what is in progress). `None` for event and short messages.
    #[serde(default)]
    pub question_key: Option<String>,
    #[serde(default)]
    pub question: Option<String>,
    /// The chat app chat that asked, for channel turns.
    #[serde(default)]
    pub asked_from: Option<ChannelOrigin>,
    /// Other chats that asked the same question while this turn ran; its
    /// answer is delivered to them too. Bounded.
    #[serde(default)]
    pub also_deliver: Vec<ChannelOrigin>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostedConnectReference {
    pub id: String,
    pub service_slug: String,
    pub service_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionAttempt {
    pub epoch: i64,
    pub claim_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_delivery: Option<Box<ChatRestartSource>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartAdmission {
    /// A fenced local terminal disposition; retained material cannot be replayed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retained_recovery_unavailable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continued_after_restart: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<super::coordination::SlotToken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reattach: Option<ReattachDeployment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<ReattachWindow>,
    pub source: RestartSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_source: Option<TeamRestartSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_source: Option<Box<ChatRestartSource>>,
    pub initiating_message_id: String,
    pub initiating_seq: i64,
    pub reply_id: String,
    pub actor_id: String,
    pub agent_id: String,
    pub agent_owner_id: String,
    pub model: String,
    pub credential_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub credential_ended: bool,
    pub event_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReattachDeployment {
    pub destination_hash: String,
    pub limits: ReattachLimits,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_origin: Option<Box<PlatformTurnOrigin>>,
    pub turn_id: String,
    pub credential_id: String,
    pub window_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_hash: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSecretFence {
    pub api_key_id: String,
    pub min_state_version: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReattachWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_authority: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub channel_capacity_retry: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<WindowRefusal>,
    #[serde(default)]
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_continuation: Option<Continuations>,
    pub key: String,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<mongodb::bson::Binary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_context_version: Option<u8>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub capacity_deadline: DateTime<Utc>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub absence_retry_before: Option<DateTime<Utc>>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRefusal {
    pub status: u16,
    pub code: String,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Continuations {
    pub maximum: u32,
    pub count: u32,
    pub previous: Option<String>,
}

impl std::fmt::Debug for ReattachWindow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReattachWindow")
            .finish_non_exhaustive()
    }
}

fn contract_absence_retention_seconds() -> u32 {
    7 * 24 * 60 * 60
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReattachLimits {
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_watch: Option<CredentialWatchLimits>,
    pub recent_events: u32,
    pub max_events: u32,
    pub max_event_bytes: u32,
    #[serde(default = "contract_absence_retention_seconds")]
    pub absence_retention_seconds: u32,
    pub retention_seconds: u32,
    pub max_subscribers_per_response: u32,
    pub max_subscribers_per_owner: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialWatchLimits {
    pub interval_seconds: u32,
    pub model_request_max_age_seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TeamRestartSource {
    Assignment { report_to: String },
    GroupMember { group_id: String, upper_seq: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatRestartSource {
    PersonalManager {
        origin: Box<PlatformTurnOrigin>,
    },
    PrivateChannel {
        event_id: String,
        origin: ChannelOrigin,
    },
    Wake {
        report_to: Option<String>,
        reply_channel: Option<ChannelOrigin>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RestartSource {
    FirstPartyOwner,
    Trigger {
        run_id: String,
    },
    Automation {
        work: super::trigger_run::AutomationWork,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestartOffer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    pub from_worker: String,
    pub reason: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub offered_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub due_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
}

/// Runtime identity captured before a machine operation is issued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineTurnScope {
    pub node_id: String,
    pub runtime_id: String,
}

/// Absent on old rows: their existing title is final until the owner renames it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleSource {
    Provisional,
    Generated,
    #[default]
    User,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GallerySkillState {
    Queued,
    Admitted,
    Cancelled,
    Unavailable,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GallerySkillLaunch {
    pub slug: String,
    pub reference: super::catalog_skill_revision::SkillReference,
    pub state: GallerySkillState,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GallerySkillsetLaunch {
    pub slug: String,
    pub reference: super::ornn_skillset::SkillsetReference,
    pub state: GallerySkillState,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantConversation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gallery_skill: Option<GallerySkillLaunch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gallery_skillset: Option<GallerySkillsetLaunch>,
    /// A visitor session belongs to one provider consent. Owner homes use
    /// per-turn provenance and never acquire this whole-conversation parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_grant: Option<super::channel_meta::GrantRef>,
    /// Hot-path hint only. Receipt cleanup never depends on this marker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automation_v2: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_head: Option<super::generated_artifact::DeliveryHead>,
    #[serde(default)]
    pub collaboration: Option<super::assistant_group_collaboration::ExecutionBinding>,
    /// Server-created, tool-free visitor model initialization. Never client input.
    #[serde(default)]
    pub guest_model_setup: bool,
    /// Invocation conversations always enforce live execution independently of the legacy rollout.
    #[serde(default)]
    pub invocation_controlled: bool,
    /// The invocation generation allowed to reuse this encrypted credential.
    #[serde(default)]
    pub credential_invocation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_window: Option<StoppedWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_secret_fence: Option<ThreadSecretFence>,
    #[serde(default)]
    pub platform_thread: Option<PlatformThread>,
    /// Internal conversion fence; typed settlement must preserve it until exact cleanup completes.
    #[serde(default)]
    pub platform_cleanup_pending: bool,
    #[serde(default)]
    pub platform_cleanup_id: Option<String>,
    /// Human opt-in only; command previews are encrypted and expire within 30 days.
    #[serde(default)]
    pub machine_previews: bool,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub title: String,
    #[serde(default)]
    pub title_source: TitleSource,
    /// First-party UI language for title generation only, never agent instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_language: Option<String>,
    /// Display only. Private channel notices use the original chat's setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_notice_language: Option<super::nyxbot_channel::NoticeLanguage>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_notice_turn: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::models::bson_datetime::optional"
    )]
    pub policy_notice_at: Option<DateTime<Utc>>,
    /// Exact route admitted by an owner on this thread, including legacy channel
    /// threads whose profile differs from the agent default. Never browser input.
    #[serde(default)]
    pub owner_model_route: Option<Box<super::assistant_agent::OwnerModelRoute>>,
    #[serde(default)]
    pub access_mode: AccessMode,
    pub nyxagent_session_id: Option<String>,
    /// Server-only instruction state, committed with the upstream session.
    /// Older rows/replicas may omit it. Never expose its marker in a DTO or Debug.
    #[serde(default)]
    pub nyxagent_instruction_binding: Option<InstructionBinding>,
    pub nyxagent_last_response_id: Option<String>,
    pub credential_api_key_id: String,
    pub message_count: i64,
    pub active_turn: Option<ActiveTurn>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub context_reset_at: Option<DateTime<Utc>>,
    pub context_reset_reason: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    /// Denormalized from the owning agent's kind.
    #[serde(default)]
    pub role: AgentRole,
    /// The agent (`assistant_agents._id`) this thread belongs to. `None` on
    /// rows written before agents existed; they belong to the owner's NyxBot.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Dedicated/per-run automation threads never become an agent's home,
    /// including when its previous home was deleted. Explicit home runs leave this false.
    #[serde(default)]
    pub automation_thread: bool,
    /// Dedicated execution remains isolated between turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_continuation: Option<Box<super::guild_turn::Continuation>>,
    /// Voice task threads are private execution contexts for a visible call.
    /// Trigger automation threads intentionally leave this absent.
    #[serde(default)]
    pub voice_parent_conversation_id: Option<String>,
    /// Stable agent owner binding; the conversation itself belongs to the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_owner_id: Option<String>,
    /// Specialist use revision at which the current thread credential was admitted.
    #[serde(flatten)]
    pub member_use: super::org_membership::MemberUse,
    /// Actor-owned private history survives withdrawal of personal-agent sharing.
    #[serde(default)]
    pub shared_agent_thread: bool,
    /// L1 enrollment cohort. Missing or zero-valued legacy rows are not
    /// eligible evidence; new rows set this only when learning is enabled and
    /// the owner/member has opted in.
    #[serde(default)]
    pub learning_epoch: Option<i64>,
    /// Legacy assignment marker written for old readers only: the NyxBot
    /// thread that assigned the newest work. New code reads the turn snapshot
    /// (`ActiveTurn::report_to`), never this field.
    #[serde(default)]
    pub report_to: Option<String>,
    /// Bounded wake-up queue drained by the next event turn.
    #[serde(default)]
    pub pending_events: Vec<AgentEvent>,
    /// Consecutive event turns since the last user message (loop guard).
    #[serde(default)]
    pub event_streak: i32,
    /// Set on threads that answer a channel bot.
    #[serde(default)]
    pub channel: Option<ChannelOrigin>,
    /// An agent's own thread that the owner also reaches from their private
    /// chats: the chat the owner last wrote from, where asynchronous replies
    /// go. Cleared when the owner writes in the NyxID app.
    #[serde(default)]
    pub reply_channel: Option<ChannelOrigin>,
    /// The consent that selected the current asynchronous reply destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_channel_meta_grant: Option<super::channel_meta::GrantRef>,
    /// Legacy slot for older delivery hooks. Current settlements preserve it
    /// and publish their own destinations on the exact reply.
    #[serde(default)]
    pub deliver_also: Vec<ChannelOrigin>,
    /// Set on a member's hidden thread in a group chat: the agent speaks in
    /// the group through it, with its own key and memory.
    #[serde(default)]
    pub group_id: Option<String>,
    /// The newest group message this member has already been given.
    #[serde(default)]
    pub group_seen_seq: i64,
    #[serde(default)]
    pub group_request_id: Option<String>,
    /// The newest turn was started by someone other than the owner, e.g. a
    /// member of a group chat. Its tool calls are restricted (NyxBot: none;
    /// specialists: their grants, as far as the owner's guest access for each
    /// service allows). Kept after the turn settles so late tool calls stay
    /// restricted.
    #[serde(default)]
    pub guest_turn: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct InstructionBinding {
    /// Initial instructions plus accepted text inputs in this live session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_input_chars: Option<u32>,
    pub session_id: String,
    pub fingerprint: String,
    /// None when adopting a legacy session whose initial context had no marker.
    pub marker: Option<String>,
    pub guest: bool,
}

impl std::fmt::Debug for InstructionBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstructionBinding").finish_non_exhaustive()
    }
}

impl AssistantConversation {
    pub fn credential_version_floor(&self) -> i64 {
        self.thread_secret_fence
            .as_ref()
            .filter(|fence| fence.api_key_id == self.credential_api_key_id)
            .map_or(0, |fence| fence.min_state_version)
    }

    pub fn owns_agent(&self, agent_id: &str) -> bool {
        self.agent_id.as_deref() == Some(agent_id)
            && self
                .agent_owner_id
                .as_ref()
                .is_none_or(|owner| owner == &self.user_id)
            && !self.shared_agent_thread
            && self.collaboration.is_none()
    }

    pub fn is_subagent(&self) -> bool {
        self.role == AgentRole::Subagent
    }
}

impl std::fmt::Debug for AssistantConversation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantConversation")
            .field("id", &self.id)
            .field("message_count", &self.message_count)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningResponse {
    /// Key generation that owns this response; server-only.
    #[serde(default)]
    pub credential_api_key_id: String,
    pub response_id: String,
    pub session_id: String,
}

impl std::fmt::Debug for RunningResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningResponse")
            .field("response_id", &self.response_id)
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

//! Human-only HTTP adapter. Detached execution owns the upstream stream and permit;
//! a browser is only a subscriber. Stop is a durable, owner-scoped request.
use crate::services::job_health::assistant::LiveReply;
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{Request, StatusCode},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Instant;
use std::{collections::HashMap, convert::Infallible, time::Duration};
#[cfg(test)]
use tokio::sync::Mutex;
use tokio::sync::broadcast;
use tracing::Instrument;
use uuid::Uuid;

#[cfg(test)]
use crate::services::assistant_nyxagent::TurnError;
use crate::services::assistant_nyxagent_runtime::Events;
#[cfg(test)]
use crate::services::assistant_nyxagent_runtime::{
    STREAM_BOUNDS, SettledExecution, StreamBounds, TEST_STREAM_BOUNDS, complete_turn,
    proxy_turn_error, sanitize_upstream_request_id, stream_timeout, upstream_error_code,
};

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{AssistantConversation, TurnOrigin},
        assistant_message::AssistantMessage,
    },
    mw::{auth::AuthUser, rate_limit::DirectChatPermit},
    services::{
        assistant_acknowledgement_service as acknowledgements,
        assistant_agent_credential_service::{self as credentials, AssistantCredential},
        assistant_nyxagent as engine, assistant_service,
        assistant_workspaces::operations::panel,
        billing::route_inventory::BillingRoutePolicy,
    },
};

#[derive(Serialize)]
pub struct MachineReceiptResponse {
    pub operation_id: String,
    pub node_id: String,
    pub machine_name: Option<String>,
    pub agent_id: String,
    pub context_mode: Option<String>,
    pub action: String,
    pub status: String,
    pub job_id: Option<String>,
    pub exit_code: Option<i64>,
    pub bytes: Option<u64>,
    pub duration_ms: Option<u64>,
    pub error_code: Option<u32>,
    pub screenshot_id: Option<String>,
    pub preview_id: Option<String>,
    pub preview_enabled: bool,
}
impl From<crate::models::machine_receipt::MachineReceipt> for MachineReceiptResponse {
    fn from(row: crate::models::machine_receipt::MachineReceipt) -> Self {
        Self {
            operation_id: row.operation_id,
            node_id: row.node_id,
            machine_name: None,
            agent_id: row.agent_id,
            context_mode: row.context_mode,
            action: row.action,
            status: row.status,
            job_id: row.job_id,
            exit_code: row.exit_code,
            bytes: row.bytes,
            duration_ms: row.duration_ms,
            error_code: row.error_code,
            screenshot_id: row.screenshot_id,
            preview_id: row.preview_id,
            preview_enabled: row.preview_enabled,
        }
    }
}

pub(crate) async fn resolve_machine_names(
    db: &mongodb::Database,
    viewer: &str,
    receipts: Vec<&mut MachineReceiptResponse>,
) -> AppResult<()> {
    let names = Box::pin(crate::services::machine_activity_service::machine_names(
        db,
        viewer,
        receipts.iter().map(|r| r.node_id.clone()).collect(),
    ))
    .await?;
    for receipt in receipts {
        receipt.machine_name = names.get(&receipt.node_id).cloned();
    }
    Ok(())
}

#[derive(Serialize)]
struct ActivityDecisionResponse {
    kind: String,
    id: String,
    state: String,
}

#[derive(Serialize)]
struct MemoryRecoveryResponse {
    failed_activity_id: String,
    part: u8,
    total: u8,
    committed: bool,
}

#[derive(Serialize)]
pub struct ServiceToolOutcomeResponse {
    stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    downstream_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection_id: Option<String>,
}

impl From<crate::models::assistant_conversation::ServiceToolOutcome>
    for ServiceToolOutcomeResponse
{
    fn from(row: crate::models::assistant_conversation::ServiceToolOutcome) -> Self {
        Self {
            stage: row.stage,
            downstream_status: row.downstream_status,
            error_code: row.error_code,
            operation: row.operation,
            connection_id: row.connection_id,
        }
    }
}

#[derive(Serialize)]
pub struct ActivityResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<ActivityDecisionResponse>,
    pub(crate) machine: Option<MachineReceiptResponse>,
    id: String,
    label: String,
    status: String,
    started_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<crate::models::assistant_conversation::ActivityFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_outcome: Option<ServiceToolOutcomeResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_recovery: Option<MemoryRecoveryResponse>,
}
impl From<crate::models::assistant_conversation::TurnActivity> for ActivityResponse {
    fn from(row: crate::models::assistant_conversation::TurnActivity) -> Self {
        Self {
            decision: row.decision.map(|d| ActivityDecisionResponse {
                kind: d.kind,
                id: d.id,
                state: d.state,
            }),
            machine: row.machine.map(|m| (*m).into()),
            id: row.id,
            label: row.label,
            status: row.status,
            started_at: row.started_at,
            ended_at: row.ended_at,
            failure: row.failure,
            service_outcome: row.service_outcome.map(Into::into),
            memory_recovery: row
                .memory_recovery
                .filter(|part| !part.unlinked)
                .map(|part| MemoryRecoveryResponse {
                    failed_activity_id: part.failed_activity_id,
                    part: part.part,
                    total: part.total,
                    committed: part.committed,
                }),
        }
    }
}
#[derive(Serialize)]
pub struct AttachmentResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<DateTime<Utc>>,
    expired: bool,
    image_input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_input_reason: Option<String>,
    origin: String,
    pages: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pdf: Option<crate::models::assistant_upload::PdfCoverage>,
    id: String,
    content_type: String,
    size: i64,
    label: String,
}
impl From<crate::models::assistant_conversation::TurnAttachment> for AttachmentResponse {
    fn from(mut row: crate::models::assistant_conversation::TurnAttachment) -> Self {
        if let Some(pdf) = &mut row.pdf {
            crate::services::assistant_upload_service::pdf_vision::discard_unconfirmed_images(
                pdf,
                "image_delivery_unconfirmed",
            );
        }
        Self {
            filename: row.artifact.filename,
            source: row.artifact.source,
            result_version: row.artifact.content_revision,
            preview_kind: row.artifact.preview_kind,
            expires_at: row.artifact.expires_at,
            expired: false,
            image_input: row.image_input,
            image_input_reason: row.image_input_reason,
            origin: row.origin,
            pages: row.pages,
            pdf: row.pdf,
            id: row.id,
            content_type: row.content_type,
            size: row.size,
            label: row.label,
        }
    }
}
/// The page already authorized these attachments through its conversation/group.
pub(crate) async fn mark_expired_attachments(
    db: &mongodb::Database,
    user: &str,
    attachments: Vec<&mut AttachmentResponse>,
) -> AppResult<()> {
    let ids = attachments.iter().map(|a| a.id.clone()).collect::<Vec<_>>();
    let availability = Box::pin(
        crate::services::assistant_upload_retention::transcript_availability(db, user, &ids),
    )
    .await?;
    for attachment in attachments {
        attachment.expired = availability.expired.contains(&attachment.id);
        if let Some(expiry) = availability.cma_expiry.get(&attachment.id) {
            attachment.expires_at = Some(*expiry);
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub struct PlatformThreadResponse {
    platform: String,
    manager_id: String,
    binding_id: String,
    binding_generation: i64,
}
impl From<&crate::models::assistant_conversation::PlatformThread> for PlatformThreadResponse {
    fn from(thread: &crate::models::assistant_conversation::PlatformThread) -> Self {
        Self {
            platform: thread.platform.clone(),
            manager_id: thread.profile_id.clone(),
            binding_id: thread.binding_id.clone(),
            binding_generation: thread.binding_generation,
        }
    }
}
#[derive(Serialize)]
pub struct PlatformTurnOriginResponse {
    binding_id: String,
    binding_generation: i64,
    manager_authority_epoch: i64,
    personal_control_revision: i64,
}
impl From<&crate::models::assistant_conversation::PlatformTurnOrigin>
    for PlatformTurnOriginResponse
{
    fn from(origin: &crate::models::assistant_conversation::PlatformTurnOrigin) -> Self {
        Self {
            binding_id: origin.thread.binding_id.clone(),
            binding_generation: origin.thread.binding_generation,
            manager_authority_epoch: origin.manager_authority_epoch,
            personal_control_revision: origin.personal_control_revision,
        }
    }
}
#[derive(Serialize)]
pub struct StreamReplyResponse {
    message_id: String,
    block_id: String,
    cursor: i64,
    text: String,
}
impl From<crate::models::assistant_conversation::StreamReply> for StreamReplyResponse {
    fn from(reply: crate::models::assistant_conversation::StreamReply) -> Self {
        Self {
            message_id: reply.message_id,
            block_id: reply.block_id,
            cursor: reply.cursor,
            text: reply.text,
        }
    }
}
#[derive(Serialize)]
pub struct ActiveTurnResponse {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    continued_after_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<StreamReplyResponse>,
    /// Waiting for one of the owner's running slots; also reported through
    /// the capacity-wait fields for clients that predate it.
    queued: bool,
    waiting_for_capacity: bool,
    capacity_wait_note_origin: Option<String>,
    engine_request_started_at: Option<DateTime<Utc>>,
    capacity_wait_started_at: Option<DateTime<Utc>>,
    capacity_wait_deadline: Option<DateTime<Utc>>,
    platform_origin: Option<PlatformTurnOriginResponse>,
    response_id: Option<String>,
    steering_allowed: bool,
    stop_requested: bool,
    continuations: u32,
    activity_total: i64,
    turn_id: String,
    started_at: DateTime<Utc>,
    activities: Vec<ActivityResponse>,
    attachments: Vec<AttachmentResponse>,
}
#[derive(Serialize)]
pub struct AgentRefResponse {
    pub id: String,
    pub kind: crate::models::assistant_agent::AgentKind,
    pub name: String,
    pub display_name: Option<String>,
    pub avatar: Option<crate::services::assistant_avatar_service::AvatarView>,
    /// Destroyed agents' threads are read-only.
    pub destroyed: bool,
}
#[derive(Serialize)]
pub struct ChannelOriginResponse {
    parent_chat_id: Option<String>,
    thread_id: Option<String>,
    parent_title: Option<String>,
    platform: String,
    /// The channel bot connection (`/nyxagent/channels/{id}`).
    channel_agent_id: String,
    bot_label: Option<String>,
    /// The chat this thread answers (`/nyxagent/channels/{id}/chats`), its
    /// kind (`private`, `group`, `channel`) and name, when known.
    chat_id: Option<String>,
    chat_kind: Option<String>,
    chat_title: Option<String>,
}
#[derive(Serialize)]
pub struct ConversationResponse {
    platform_thread: Option<PlatformThreadResponse>,
    id: String,
    title: String,
    title_source: crate::models::assistant_conversation::TitleSource,
    model: String,
    reasoning_effort: Option<String>,
    model_unavailable: bool,
    /// Always `full`: the Ask/Full choice was retired. Kept for older clients.
    access_mode: crate::models::assistant_conversation::AccessMode,
    created_at: DateTime<Utc>,
    last_message_at: DateTime<Utc>,
    message_count: i64,
    pending_acknowledgements: u32,
    active_turn: Option<ActiveTurnResponse>,
    context_reset_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_notice_at: Option<DateTime<Utc>>,
    context_reset_reason: Option<String>,
    role: crate::models::assistant_conversation::AgentRole,
    /// Presentation eligibility only; never an execution or permission grant.
    handoff_eligible: bool,
    /// This is the tool-free, card-only workspace review view.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    workspace_review: bool,
    /// The agent this thread belongs to; `None` only when it could not be
    /// resolved (legacy rows resolve to the owner's NyxBot).
    agent: Option<AgentRefResponse>,
    /// Wake-up events waiting for this thread's next turn.
    pending_events: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    gallery_skill: Option<GallerySkillResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gallery_skillset: Option<GallerySkillResponse>,
    channel: Option<ChannelOriginResponse>,
}
#[derive(Serialize)]
struct GallerySkillResponse {
    slug: String,
    state: crate::models::assistant_conversation::GallerySkillState,
}

impl ConversationResponse {
    async fn project_model(&mut self, db: &mongodb::Database, actor: &str) -> AppResult<()> {
        let public =
            crate::services::assistant_platform_model::public_selection(db, actor, &self.model)
                .await?;
        self.model_unavailable = self.model.starts_with("nyxid/") && public.is_empty();
        self.model = public;
        Ok(())
    }

    fn with_artifacts(mut self, enabled: bool) -> Self {
        if !enabled && let Some(turn) = self.active_turn.as_mut() {
            turn.attachments
                .retain(|a| a.origin != "generated_artifact");
        }
        self
    }

    /// Attach the owning agent (legacy rows belong to NyxBot).
    pub(crate) fn with_agent(
        mut self,
        agent_id: Option<&str>,
        agents: &[crate::models::assistant_agent::AssistantAgent],
    ) -> Self {
        let agent = match agent_id {
            Some(id) => agents.iter().find(|agent| agent.id == id),
            None => agents.iter().find(|agent| agent.is_nyxbot()),
        };
        self.agent = agent
            .map(|agent| AgentRefResponse {
                id: agent.id.clone(),
                kind: agent.kind,
                name: agent.name.clone(),
                display_name: agent.display_name.clone(),
                avatar: crate::services::assistant_avatar_service::view(agent.avatar.as_ref()),
                destroyed: agent.destroyed_at.is_some(),
            })
            .or(self.agent);
        self
    }
    /// Fill in a channel thread's bot and chat.
    pub(crate) fn with_chat(
        mut self,
        details: &std::collections::HashMap<String, super::nyxbot::chats::ChatDetails>,
    ) -> Self {
        if let (Some(channel), Some(detail)) = (self.channel.as_mut(), details.get(&self.id)) {
            channel.bot_label = Some(detail.bot_label.clone());
            channel.chat_id = detail.chat_id.clone();
            channel.chat_kind = detail.kind.clone();
            channel.chat_title = detail.title.clone();
            channel.parent_chat_id = detail.parent_chat_id.clone();
            channel.thread_id = detail.thread_id.clone();
            channel.parent_title = detail.parent_title.clone();
        }
        self
    }
}
impl ConversationResponse {
    pub(crate) fn from_row(row: AssistantConversation, policy_enabled: bool) -> Self {
        use crate::services::assistant_model_policy::{channel_work, preference};
        let model = preference(
            &row.model,
            row.model_choice.as_deref(),
            policy_enabled,
            channel_work(&row),
        )
        .to_owned();
        let active_turn = engine::live_turn(&row, Utc::now()).map(|turn| ActiveTurnResponse {
            continued_after_restart: turn
                .restart_admission
                .as_ref()
                .is_some_and(|source| source.continued_after_restart),
            reply: None,
            queued: turn.queued_at.is_some(),
            waiting_for_capacity: turn.waiting_for_capacity || turn.queued_at.is_some(),
            capacity_wait_note_origin: turn.capacity_wait_note_origin.clone(),
            engine_request_started_at: turn.engine_request_started_at,
            capacity_wait_started_at: turn.queued_at.or(turn.capacity_wait_started_at),
            capacity_wait_deadline: turn.queue_deadline.or(turn.capacity_wait_deadline),
            platform_origin: turn
                .platform_origin
                .as_ref()
                .map(PlatformTurnOriginResponse::from),
            response_id: turn
                .running_response
                .as_ref()
                .map(|r| r.response_id.clone()),
            // A queued turn has nothing upstream to steer yet.
            steering_allowed: turn.queued_at.is_none()
                && matches!(
                    crate::services::assistant_steering::unavailable(&row, &turn.turn_id),
                    None | Some("starting")
                ),
            stop_requested: turn.stop_requested,
            continuations: turn.continuations,
            activity_total: turn.activity_total,
            turn_id: turn.turn_id.clone(),
            started_at: turn.started_at,
            activities: turn
                .activities
                .iter()
                .cloned()
                .map(ActivityResponse::from)
                .collect(),
            attachments: turn
                .attachments
                .iter()
                .cloned()
                .map(AttachmentResponse::from)
                .collect(),
        });
        Self {
            handoff_eligible: engine::handoff_thread_eligible(&row),
            workspace_review: false,
            platform_thread: row
                .platform_thread
                .as_ref()
                .map(PlatformThreadResponse::from),
            id: row.id,
            title: row.title,
            title_source: row.title_source,
            model,
            reasoning_effort: row.reasoning_effort,
            model_unavailable: false,
            access_mode: crate::models::assistant_conversation::AccessMode::Full,
            created_at: row.created_at,
            last_message_at: row.updated_at,
            message_count: row.message_count,
            pending_acknowledgements: 0,
            active_turn,
            context_reset_at: row.context_reset_at,
            policy_notice_at: row.policy_notice_at,
            context_reset_reason: row.context_reset_reason,
            role: row.role,
            agent: row.shared_agent_thread.then(|| AgentRefResponse {
                id: row.agent_id.clone().unwrap_or_default(),
                kind: crate::models::assistant_agent::AgentKind::Specialist,
                name: "Shared agent".into(),
                display_name: None,
                avatar: None,
                destroyed: false,
            }),
            pending_events: row.pending_events.len(),
            gallery_skillset: row.gallery_skillset.map(|launch| GallerySkillResponse {
                slug: launch.slug,
                state: launch.state,
            }),
            gallery_skill: row.gallery_skill.map(|launch| GallerySkillResponse {
                slug: launch.slug,
                state: launch.state,
            }),
            channel: row.channel.map(|channel| ChannelOriginResponse {
                parent_chat_id: None,
                thread_id: None,
                parent_title: None,
                platform: channel.platform,
                channel_agent_id: channel.nyxbot_channel_id,
                bot_label: None,
                chat_id: None,
                chat_kind: None,
                chat_title: None,
            }),
        }
    }
}
#[derive(Serialize)]
struct VoiceTranscriptResponse {
    session_id: String,
    segment_id: String,
    start_ms: i64,
    end_ms: i64,
    sealed: bool,
    complete: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    interrupted: bool,
    delivery: String,
    request_id: Option<String>,
    backend_message_id: Option<String>,
}
impl From<crate::models::assistant_message::VoiceTranscript> for VoiceTranscriptResponse {
    fn from(v: crate::models::assistant_message::VoiceTranscript) -> Self {
        Self {
            session_id: v.session_id,
            segment_id: v.segment_id,
            start_ms: v.start_ms,
            end_ms: v.end_ms,
            sealed: v.sealed,
            complete: v.complete,
            interrupted: v.interrupted,
            delivery: v.delivery,
            request_id: v.request_id,
            backend_message_id: v.backend_message_id,
        }
    }
}
#[derive(Serialize)]
pub struct ErrorDetailResponse {
    attempts: Option<u32>,
    capacity_wait_ms: Option<u64>,
    stage: String,
    http_status: Option<u16>,
    upstream_request_id: Option<String>,
    response_id: Option<String>,
    continuations: u32,
    turn_id: String,
    occurred_at: DateTime<Utc>,
}

impl From<crate::models::assistant_message::AssistantErrorDetail> for ErrorDetailResponse {
    fn from(value: crate::models::assistant_message::AssistantErrorDetail) -> Self {
        Self {
            attempts: value.attempts,
            capacity_wait_ms: value.capacity_wait_ms,
            stage: value.stage,
            http_status: value.http_status,
            upstream_request_id: value.upstream_request_id,
            response_id: value.response_id,
            continuations: value.continuations,
            turn_id: value.turn_id,
            occurred_at: value.occurred_at,
        }
    }
}

#[derive(Serialize)]
pub struct ChannelDeliveryResponse {
    status: String,
    heard_prefix_chars: Option<i64>,
    heard_prefix_matches_sent: bool,
}

#[derive(Serialize)]
struct ChannelBotNoticeResponse {
    kind: String,
    platform: String,
    bot_label: Option<String>,
    bot_username: Option<String>,
    agent: Option<String>,
}

#[derive(Serialize)]
pub struct MachineHandoffResponse {
    machine: String,
    requested: bool,
}

#[derive(Serialize)]
struct WorkspaceAskResponse {
    workspace: String,
    item: Option<String>,
    ask: String,
    count: u32,
    kind: String,
    sender: String,
    title: String,
    question: String,
    shortened: bool,
    sender_fallback: bool,
    title_fallback: bool,
}

#[derive(Serialize)]
pub struct TurnMetadataResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_ask: Option<Box<WorkspaceAskResponse>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    connect_links: Vec<HostedConnectResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    desktop_handoff_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine_handoff: Option<MachineHandoffResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_policy_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_policy_notice: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    channel_bot_notices: Vec<Option<ChannelBotNoticeResponse>>,
    failure_reason: Option<TurnFailureReasonResponse>,
    channel_delivery: Option<ChannelDeliveryResponse>,
    attempts: Option<u32>,
    capacity_wait_ms: Option<u64>,
}

#[derive(Serialize)]
pub struct HostedConnectResponse {
    id: String,
    service_name: String,
    service_slug: String,
}

#[derive(Serialize)]
pub struct ModelRouteDiagnosticResponse {
    reason: String,
    unknown_fields: Vec<String>,
}

#[derive(Serialize)]
pub struct ArtifactDeliveryResponse {
    rejected: Vec<RejectedArtifactResponse>,
    state: String,
    count: usize,
    recovery_available: bool,
}

#[derive(Serialize)]
pub struct RejectedArtifactResponse {
    index: usize,
    filename: String,
    reason: &'static str,
}
impl From<crate::models::generated_artifact::RejectedFile> for RejectedArtifactResponse {
    fn from(file: crate::models::generated_artifact::RejectedFile) -> Self {
        use crate::models::generated_artifact::RejectionReason;
        Self {
            index: file.index,
            filename: file.filename,
            reason: match file.reason {
                RejectionReason::Invalid => "invalid",
                RejectionReason::TooLarge => "too_large",
                RejectionReason::Unavailable => "unavailable",
                RejectionReason::Missing => "missing",
            },
        }
    }
}

#[derive(Serialize)]
pub struct TurnFailureReasonResponse {
    model_route: Option<ModelRouteDiagnosticResponse>,
    source: String,
    stage: String,
    code: String,
    http_status: Option<u16>,
    nyxid_error_code: Option<u32>,
}

/// Presentation derived only from durable activity evidence, never model text.
/// A completed call is not a promise about all of its downstream effects.
#[derive(Serialize)]
pub struct ActionOutcomeResponse {
    summary: String,
    complete: bool,
    actions: Vec<ActionOutcomeItem>,
    retry_warning: Option<String>,
}

#[derive(Serialize)]
struct ActionOutcomeItem {
    #[serde(skip)]
    effect: engine::ActionEffect,
    activity_id: String,
    label: String,
    status: &'static str,
    summary: String,
}

impl ActionOutcomeResponse {
    fn from_message(row: &AssistantMessage) -> Option<Self> {
        if row.role != "assistant" || row.status != "failed" {
            return None;
        }
        // Old writers did not retain a completeness counter. An empty legacy
        // list proves nothing; preserve the old UI rather than claiming no work.
        if row.activity_count.is_none() && row.activities.is_empty() {
            return None;
        }
        use engine::ActionEffect;
        let complete = engine::check_activity_record(
            row.error_code.as_deref(),
            row.activity_count,
            row.activity_total,
            &row.activities,
        )
        .is_ok();
        let actions: Vec<_> = row
            .activities
            .iter()
            .map(|activity| {
                let effect = engine::action_effect(activity);
                let decision = activity.decision.as_ref().map(|d| d.state.as_str());
                let completed = activity.completed();
                let duplicate = activity
                    .failure
                    .as_ref()
                    .is_some_and(|failure| failure.kind == engine::RETRY_DUPLICATE_ACTION);
                let (status, prefix) = if completed {
                    ("completed", "Completed tool call")
                } else if effect == ActionEffect::Uncertain {
                    ("uncertain", "Outcome uncertain")
                } else if matches!(
                    activity.service_outcome.as_ref().map(|o| o.stage.as_str()),
                    Some("policy_refusal" | "invalid_request" | "connection_unavailable")
                ) {
                    ("refused", "Refused")
                } else {
                    ("failed", "Failed")
                };
                let summary = if let Some(
                    state @ ("waiting" | "allowed" | "denied" | "expired" | "cancelled"),
                ) = decision
                {
                    let label = match state {
                        "waiting" => "Waiting for approval",
                        "allowed" => "Allowed; completion unconfirmed",
                        "denied" => "Declined",
                        "expired" => "Approval expired",
                        _ => "Cancelled; completion unconfirmed",
                    };
                    format!("{label}: {}", activity.label)
                } else if duplicate {
                    format!("Previously completed; not repeated: {}", activity.label)
                } else if completed && activity.label == "nyxid__create_schedule" {
                    "Created a scheduled automation".into()
                } else {
                    format!("{prefix}: {}", activity.label)
                };
                ActionOutcomeItem {
                    activity_id: activity.id.clone(),
                    label: activity.label.clone(),
                    effect,
                    status,
                    summary,
                }
            })
            .collect();
        let uncertain = !complete || actions.iter().any(|a| a.effect == ActionEffect::Uncertain);
        let changes: Vec<_> = actions
            .iter()
            .filter(|a| a.effect == ActionEffect::Changed)
            .map(|a| a.summary.as_str())
            .collect();
        let (summary, retry_warning) = if uncertain {
            (
                "Some actions may have taken effect. Review their results before trying again.",
                Some(
                    "Some actions may already have taken effect. Retrying may repeat them.".into(),
                ),
            )
        } else if actions.is_empty() {
            ("No actions were taken.", None)
        } else if changes.is_empty() {
            ("Nothing was changed. You can try again.", None)
        } else {
            let mut completed = changes[..changes.len().min(3)].join("; ");
            if changes.len() > 3 {
                completed.push_str("; and other recorded calls");
            }
            (
                "These actions completed before the reply failed.",
                Some(format!(
                    "This request already did the following: {completed}. Retrying may repeat it."
                )),
            )
        };
        Some(Self {
            summary: summary.into(),
            complete,
            actions,
            retry_warning,
        })
    }
}

#[derive(Serialize)]
pub struct MessageResponse {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    continued_after_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    artifact_delivery: Option<ArtifactDeliveryResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action_outcome: Option<ActionOutcomeResponse>,
    platform_origin: Option<PlatformTurnOriginResponse>,
    recovery: Option<RecoveryResponse>,
    pub feedback: Option<crate::handlers::assistant_feedback::FeedbackResponse>,
    steering: Option<steering::SteeringResponse>,
    voice: Option<VoiceTranscriptResponse>,
    execution_pending: bool,
    continuation_of: Option<String>,
    id: String,
    seq: i64,
    turn_id: String,
    role: String,
    text: String,
    status: String,
    error_code: Option<String>,
    upstream_error_code: Option<String>,
    error_detail: Option<ErrorDetailResponse>,
    turn_metadata: Option<TurnMetadataResponse>,
    created_at: DateTime<Utc>,
    activities: Vec<ActivityResponse>,
    attachments: Vec<AttachmentResponse>,
    /// A user message written in a chat app: its platform.
    via: Option<String>,
    activity_total: i64,
    /// Who started the turn this message opens (`user`, `event`, `trigger`,
    /// ...); absent on rows written before it was recorded.
    origin: Option<crate::models::assistant_conversation::TurnOrigin>,
    /// The automation an automation-started message came from, while its run
    /// record is retained.
    automation: Option<AutomationRunResponse>,
}
#[derive(Serialize)]
pub struct AutomationRunResponse {
    trigger_id: String,
    run_id: String,
    label: String,
}
impl From<AssistantMessage> for MessageResponse {
    fn from(row: AssistantMessage) -> Self {
        Self {
            continued_after_restart: row
                .turn_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.continued_after_restart),
            artifact_delivery: None,
            action_outcome: ActionOutcomeResponse::from_message(&row),
            platform_origin: row
                .platform_origin
                .as_ref()
                .map(PlatformTurnOriginResponse::from),
            recovery: None,
            feedback: None,
            steering: row
                .steering
                .as_deref()
                .map(steering::SteeringResponse::from),
            voice: row.voice.map(VoiceTranscriptResponse::from),
            execution_pending: row.execution_pending,
            continuation_of: row.continuation_of,
            id: row.id,
            seq: row.seq,
            turn_id: row.turn_id,
            role: row.role,
            text: row.text,
            status: row.status,
            error_code: row.error_code,
            upstream_error_code: row.upstream_error_code,
            error_detail: row.error_detail.map(ErrorDetailResponse::from),
            turn_metadata: row.turn_metadata.map(|data| TurnMetadataResponse {
                workspace_ask: data.workspace_ask.map(|ask| {
                    Box::new(WorkspaceAskResponse {
                        workspace: ask.workspace,
                        item: ask.item,
                        ask: ask.ask,
                        count: ask.count,
                        kind: ask.kind,
                        sender: ask.sender,
                        title: ask.title,
                        question: ask.question,
                        shortened: ask.shortened,
                        sender_fallback: ask.sender_fallback,
                        title_fallback: ask.title_fallback,
                    })
                }),
                connect_links: data
                    .connect_links
                    .into_iter()
                    .map(|link| HostedConnectResponse {
                        id: link.id,
                        service_name: link.service_name,
                        service_slug: link.service_slug,
                    })
                    .collect(),
                desktop_handoff_turn_id: data.desktop_handoff_turn_id,
                machine_handoff: data.machine_handoff.map(|handoff| MachineHandoffResponse {
                    machine: handoff.machine,
                    requested: handoff.requested,
                }),
                model_policy_reason: data.model_policy_reason,
                model_policy_notice: data.model_policy_notice.map(|model| {
                    if model.starts_with("nyxid/") {
                        String::new()
                    } else {
                        model
                    }
                }),
                channel_bot_notices: data
                    .channel_bot_notices
                    .into_iter()
                    .map(|notice| {
                        notice.map(|n| ChannelBotNoticeResponse {
                            kind: n.kind,
                            platform: n.platform,
                            bot_label: n.bot_label,
                            bot_username: n.bot_username,
                            agent: n.agent,
                        })
                    })
                    .collect(),
                failure_reason: data.failure_reason.map(|reason| TurnFailureReasonResponse {
                    model_route: reason.model_route.map(|d| ModelRouteDiagnosticResponse {
                        reason: d.reason,
                        unknown_fields: d.unknown_fields,
                    }),
                    source: reason.source,
                    stage: reason.stage,
                    code: reason.code,
                    http_status: reason.http_status,
                    nyxid_error_code: reason.nyxid_error_code,
                }),
                channel_delivery: data.channel_delivery.map(|e| ChannelDeliveryResponse {
                    status: e.status,
                    heard_prefix_chars: e.heard_prefix_chars,
                    heard_prefix_matches_sent: e.heard_prefix_matches_sent,
                }),
                attempts: data.attempts,
                capacity_wait_ms: data.capacity_wait_ms,
            }),
            created_at: row.created_at,
            activities: row
                .activities
                .into_iter()
                .map(ActivityResponse::from)
                .collect(),
            attachments: row
                .attachments
                .into_iter()
                .map(AttachmentResponse::from)
                .collect(),
            via: row.via,
            activity_total: row.activity_total,
            origin: row.origin,
            automation: None,
        }
    }
}

/// Names the automation behind each automation-started message on the page.
/// Its run is found by turn ID (the instruction turn) or by run ID (a
/// webhook's payload message); expired runs leave the message unnamed. Two
/// bounded reads, only when the page holds such a message.
async fn attach_automations(
    db: &mongodb::Database,
    user_id: &str,
    conversation_id: &str,
    messages: &mut [MessageResponse],
) {
    if let Err(error) = try_attach_automations(db, user_id, messages).await {
        tracing::warn!(
            %error,
            user_id,
            conversation_id,
            message_count = messages.len(),
            "Could not attach automation names to history"
        );
    }
}

async fn try_attach_automations(
    db: &mongodb::Database,
    user_id: &str,
    messages: &mut [MessageResponse],
) -> AppResult<()> {
    use futures::TryStreamExt;
    use mongodb::bson::Document;
    let trigger_origin = Some(crate::models::assistant_conversation::TurnOrigin::Trigger);
    let keys: Vec<String> = messages
        .iter()
        .filter(|m| m.origin == trigger_origin)
        .map(|m| m.turn_id.clone())
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    // (run id, trigger id, turn id, snapshotted label)
    let runs: Vec<(String, String, Option<String>, Option<String>)> = db
        .collection::<Document>(crate::models::trigger_run::COLLECTION_NAME)
        .find(doc! {"user_id": user_id, "$or": [
            {"_id": {"$in": &keys}}, {"turn_id": {"$in": &keys}},
        ]})
        .projection(doc! {"_id": 1, "trigger_id": 1, "turn_id": 1, "label": 1})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .filter_map(|run| {
            Some((
                run.get_str("_id").ok()?.to_owned(),
                run.get_str("trigger_id").ok()?.to_owned(),
                run.get_str("turn_id").ok().map(str::to_owned),
                run.get_str("label")
                    .ok()
                    .filter(|label| !label.is_empty())
                    .map(str::to_owned),
            ))
        })
        .collect();
    if runs.is_empty() {
        return Ok(());
    }
    let trigger_ids: Vec<&str> = runs
        .iter()
        .map(|(_, trigger, _, _)| trigger.as_str())
        .collect();
    let labels: HashMap<String, String> = if trigger_ids.is_empty() {
        HashMap::new()
    } else {
        db.collection::<Document>(crate::models::trigger::COLLECTION_NAME)
            .find(doc! {"_id": {"$in": trigger_ids}, "user_id": user_id})
            .projection(doc! {"_id": 1, "label": 1})
            .await?
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .filter_map(|t| {
                Some((
                    t.get_str("_id").ok()?.to_owned(),
                    t.get_str("label").ok()?.to_owned(),
                ))
            })
            .collect()
    };
    for message in messages.iter_mut().filter(|m| m.origin == trigger_origin) {
        let Some((run_id, trigger_id, _, snapshot)) = runs.iter().find(|(run, _, turn, _)| {
            *run == message.turn_id || turn.as_deref() == Some(message.turn_id.as_str())
        }) else {
            continue;
        };
        let Some(label) = labels.get(trigger_id).or(snapshot.as_ref()) else {
            continue;
        };
        message.automation = Some(AutomationRunResponse {
            trigger_id: trigger_id.clone(),
            run_id: run_id.clone(),
            label: label.clone(),
        });
    }
    Ok(())
}
#[derive(Serialize)]
pub struct RecoveryResponse {
    status: &'static str,
    reason: &'static str,
    text: Option<String>,
    attachments: Vec<String>,
}
impl From<engine::RecoveryPreview> for RecoveryResponse {
    fn from(preview: engine::RecoveryPreview) -> Self {
        Self {
            status: preview.status,
            reason: preview.reason,
            text: preview.text,
            attachments: preview.attachments.into_iter().map(|a| a.label).collect(),
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageQuery {
    limit: Option<i64>,
    cursor: Option<String>,
    /// Only this agent's threads.
    agent_id: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    card: Option<Uuid>,
    limit: Option<i64>,
    before_seq: Option<i64>,
}
pub(super) fn limit(value: Option<i64>) -> AppResult<i64> {
    let value = value.unwrap_or(50);
    if !(1..=100).contains(&value) {
        return Err(AppError::BadRequest(
            "limit must be between 1 and 100".into(),
        ));
    }
    Ok(value)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionCardQuery {
    status: crate::services::assistant_action_cards::Tab,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Serialize)]
struct ActionCardResponse {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lines: Vec<crate::models::assistant_acknowledgement::CardLine>,
    id: String,
    title: &'static str,
    agent: String,
    status: &'static str,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    decided_at: Option<DateTime<Utc>>,
    review_path: String,
}

#[derive(Serialize)]
pub struct ActionCardPage {
    cards: Vec<ActionCardResponse>,
    next_cursor: Option<String>,
}

pub async fn action_cards(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ActionCardQuery>,
) -> AppResult<Json<ActionCardPage>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let user = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user).await?;
    let (rows, next_cursor) = crate::services::assistant_action_cards::list(
        &state.db,
        &user,
        query.status,
        limit(query.limit)?,
        query.cursor.as_deref(),
    )
    .await?;
    let cards = rows
        .into_iter()
        .map(|row| {
            let name = row
                .tool_name
                .as_deref()
                .and_then(|tool| tool.strip_prefix("nyxid__"))
                .unwrap_or_default();
            ActionCardResponse {
                lines: row.lines,
                id: row.id,
                title: super::assistant_team::action_title(name, None),
                agent: row.agent,
                status: row.status,
                created_at: row.created_at,
                expires_at: row.expires_at,
                decided_at: row.decided_at,
                review_path: row.review_path,
            }
        })
        .collect();
    Ok(Json(ActionCardPage { cards, next_cursor }))
}

#[derive(Serialize)]
pub struct IndexResponse {
    conversations: Vec<ConversationResponse>,
    next_cursor: Option<String>,
}
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<PageQuery>,
) -> AppResult<Json<IndexResponse>> {
    let user_id = auth.user_id.to_string();
    let snapshot = engine::require_personal_features(&state.db, &user_id).await?;
    let features = &snapshot.enabled;
    let artifacts_enabled = features.iter().any(|key| {
        key == crate::services::feature_flag_service::ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY
    });
    let limit = limit(query.limit)?;
    let agents = crate::services::assistant_team_service::conversation_agents(
        &state.db,
        &user_id,
        &snapshot.memberships,
    )
    .await?;
    let agent = query
        .agent_id
        .as_deref()
        .and_then(|id| agents.iter().find(|agent| agent.id == id));
    let mut rows = if let Some(id) = query.agent_id.as_deref().filter(|_| agent.is_none()) {
        engine::list_shared_history(&state.db, &user_id, id, limit + 1, query.cursor.as_deref())
            .await?
    } else {
        engine::list(
            &state.db,
            &user_id,
            limit + 1,
            query.cursor.as_deref(),
            agent,
        )
        .await?
    };
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = more.then(|| engine::index_cursor(rows.last().expect("nonempty page")));
    let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    let row_refs = rows.iter().collect::<Vec<_>>();
    let (counts, chats) = tokio::try_join!(
        acknowledgements::pending_counts(&state.db, &user_id, &ids),
        super::nyxbot::chats::thread_details(&state, &user_id, &row_refs),
    )?;
    let mut conversations: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let count = counts.get(&row.id).copied().unwrap_or(0);
            let agent_id = row.agent_id.clone();
            let mut dto = ConversationResponse::from_row(
                row,
                features
                    .iter()
                    .any(|k| k == crate::services::assistant_model_policy::FLAG),
            )
            .with_artifacts(artifacts_enabled)
            .with_agent(agent_id.as_deref(), &agents)
            .with_chat(&chats);
            dto.pending_acknowledgements = count;
            dto
        })
        .collect();
    let selections = conversations
        .iter()
        .map(|c| c.model.as_str())
        .filter(|id| id.starts_with("nyxid/"))
        .collect();
    let visible = crate::services::platform_model_service::visible_selections(
        &state.db, &user_id, &snapshot, selections,
    )
    .await?;
    for dto in &mut conversations {
        if crate::services::assistant_platform_model::own::is_own(&dto.model) {
            dto.project_model(&state.db, &user_id).await?;
        } else if dto.model.starts_with("nyxid/") && !visible.contains(&dto.model) {
            dto.model.clear();
            dto.model_unavailable = true;
        }
    }
    let receipts = conversations
        .iter_mut()
        .filter_map(|c| c.active_turn.as_mut())
        .flat_map(|t| t.activities.iter_mut())
        .filter_map(|a| a.machine.as_mut())
        .collect();
    Box::pin(resolve_machine_names(&state.db, &user_id, receipts)).await?;
    Ok(Json(IndexResponse {
        conversations,
        next_cursor,
    }))
}

#[derive(Serialize)]
pub struct HistoryResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_cards: Option<bool>,
    cma_operations: Vec<CmaOperationResponse>,
    conversation: ConversationResponse,
    messages: Vec<MessageResponse>,
    acknowledgements: Vec<AcknowledgementResponse>,
    /// Pending proxy approvals raised by this chat's key; decided through
    /// `POST /approvals/requests/{id}/decide`.
    approvals: Vec<ChatApprovalResponse>,
    /// Additive history; old clients keep receiving pending-only `approvals`.
    approval_history: Vec<ChatApprovalResponse>,
    /// Things outside the chat this thread is waiting for (a bot being
    /// created, a service being connected, the owner verifying a chat app).
    /// NyxID resumes the thread by itself when each happens.
    waiting: Vec<super::nyxbot::WaitingItem>,
    before_seq: Option<i64>,
}

#[derive(Serialize)]
pub struct CmaOperationResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_requirement:
        Option<crate::services::assistant_cma_sandbox_service::SandboxSetupRequirement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_progress: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_task: Option<String>,
    id: String,
    turn_id: String,
    service_id: String,
    kind: crate::models::async_service_operation::CmaOperationKind,
    operation_id: Option<String>,
    agent_id: Option<String>,
    agent_ref_id: Option<String>,
    response_id: Option<String>,
    idempotency_key: Option<String>,
    status: Option<String>,
    phase: Option<String>,
    state: String,
    reason: Option<String>,
    monitor_name: String,
    created_at: DateTime<Utc>,
    checked_at: Option<DateTime<Utc>>,
    cma_url: Option<String>,
}
#[derive(Clone, Serialize)]
pub struct ChatApprovalResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_destination: Option<crate::services::approval_service::DecisionDestination>,
    execution_proposal:
        Option<crate::services::execution_permission_dispatch::proposals::ProposalView>,
    status: String,
    review_path: String,
    id: String,
    service_slug: String,
    service_name: String,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    presentation: Option<crate::services::approval_presentation::ApprovalPresentation>,
    approval_mode: crate::models::service_approval_config::ApprovalMode,
    agent_key_prefix: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}
impl From<engine::ChatApproval> for ChatApprovalResponse {
    fn from(row: engine::ChatApproval) -> Self {
        Self {
            decision_destination: row.decision_destination,
            execution_proposal: row.execution_proposal,
            status: row.status,
            review_path: row.review_path,
            id: row.id,
            service_slug: row.service_slug,
            service_name: row.service_name,
            summary: row.summary,
            presentation: row.presentation,
            approval_mode: row.approval_mode,
            agent_key_prefix: row.agent_key_prefix,
            created_at: row.created_at,
            expires_at: row.expires_at,
        }
    }
}
pub async fn localized_history(
    state: State<AppState>,
    auth: AuthUser,
    path: Path<String>,
    query: Query<HistoryQuery>,
    headers: axum::http::HeaderMap,
) -> AppResult<Json<HistoryResponse>> {
    let language = headers
        .get("accept-language")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split([',', ';']).next())
        .and_then(crate::services::assistant_title_service::language)
        .unwrap_or_default();
    Box::pin(history_page(state, auth, path, query, &language)).await
}

#[cfg(test)]
pub async fn history(
    state: State<AppState>,
    auth: AuthUser,
    path: Path<String>,
    query: Query<HistoryQuery>,
) -> AppResult<Json<HistoryResponse>> {
    localized_history(state, auth, path, query, Default::default()).await
}

async fn history_page(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<HistoryQuery>,
    language: &str,
) -> AppResult<Json<HistoryResponse>> {
    let user_id = auth.user_id.to_string();
    let features = engine::require_enabled_features(&state.db, &user_id).await?;
    let artifacts_enabled = features.iter().any(|key| {
        key == crate::services::feature_flag_service::ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY
    });
    let limit = limit(query.limit)?;
    if query.before_seq.is_some_and(|seq| seq <= 0) {
        return Err(AppError::BadRequest("Invalid before_seq".into()));
    }
    if let Some(card) = query.card
        && query.before_seq.is_none()
        && let Some(mut thread) = state
            .db
            .collection::<crate::models::assistant_conversation::AssistantConversation>(
                crate::models::assistant_conversation::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&id,"user_id":&user_id,"guild_run_id":{"$type":"string"}})
            .await?
    {
        super::login_client_context::require_first_party_human(&auth)?;
        let (mut card, request) = Box::pin(
            crate::services::guild::worker::authorization::review_request(
                &state.db,
                &thread,
                &card.to_string(),
                (auth.auth_method == crate::mw::auth::AuthMethod::Session).then_some(&state),
            ),
        )
        .await?
        .ok_or_else(|| AppError::NotFound("Card not found".into()))?;
        Box::pin(crate::services::guild::owners::present(
            &state,
            &user_id,
            &mut [],
            std::slice::from_mut(&mut card),
            language,
        ))
        .await;
        thread.active_turn = None;
        // A private execution reset says nothing about the outcome of this card.
        thread.context_reset_at = None;
        thread.context_reset_reason = None;
        let thread_agent_id = thread.agent_id.clone();
        let agent = state
            .db
            .collection::<crate::models::assistant_agent::AssistantAgent>(
                crate::models::assistant_agent::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&thread_agent_id,"user_id":&user_id})
            .await?;
        let mut conversation = ConversationResponse::from_row(thread, false)
            .with_agent(thread_agent_id.as_deref(), agent.as_slice());
        conversation.workspace_review = true;
        conversation.handoff_eligible = false;
        conversation.pending_events = 0;
        conversation.model.clear();
        conversation.reasoning_effort = None;
        conversation.message_count = 0;
        conversation.pending_acknowledgements = u32::from(card.status == "pending");
        let mut response = AcknowledgementResponse::for_history(card, &auth, language);
        // Preserve integer identifiers beyond JavaScript's safe range. Like
        // organization reviews, the browser displays this JSON verbatim.
        response.workspace_arguments = request.map(|args| format!("{args:#}"));
        return Ok(Json(HistoryResponse {
            workspace_cards: None,
            conversation,
            acknowledgements: vec![response],
            messages: vec![],
            cma_operations: vec![],
            approval_history: vec![],
            approvals: vec![],
            waiting: vec![],
            before_seq: None,
        }));
    }
    let setup = query.before_seq.is_none()
        && crate::services::assistant_workspaces::setup::cards_enabled(&features)
        && super::login_client_context::require_first_party_human(&auth).is_ok();
    let (mut conversation, mut rows, workspace_cards) =
        engine::history_with_cards(&state.db, &user_id, &id, limit + 1, query.before_seq, setup)
            .await?;
    let more = rows.len() > limit as usize;
    if more {
        rows.remove(0);
    }
    let before_seq = more.then(|| rows[0].seq);
    let mut acknowledgements = acknowledgements::history_for_messages(
        &state.db,
        &user_id,
        &id,
        rows.first().map(|message| message.created_at),
        &rows
            .iter()
            .map(|message| message.turn_id.clone())
            .collect::<Vec<_>>(),
    )
    .await?;
    if let Some(card) = query.card {
        acknowledgements::include_card(
            &state.db,
            &user_id,
            &id,
            &card.to_string(),
            &mut acknowledgements,
        )
        .await?;
    }
    let approval_ids: Vec<_> = rows
        .iter()
        .flat_map(|row| &row.activities)
        .chain(
            conversation
                .active_turn
                .iter()
                .flat_map(|turn| &turn.activities),
        )
        .filter_map(|activity| activity.decision.as_ref())
        .filter(|decision| decision.kind == "approval")
        .map(|decision| decision.id.as_str())
        .collect();
    let mut approvals = engine::approval_history(
        &state.db,
        &user_id,
        &conversation.credential_api_key_id,
        &approval_ids,
    )
    .await?;
    if let Some(card) = query.card {
        engine::include_execution_card(
            &state.db,
            &user_id,
            &conversation,
            &card.to_string(),
            &mut approvals,
        )
        .await?;
    }
    let mut linked_activities: Vec<_> = rows
        .iter_mut()
        .flat_map(|row| row.activities.iter_mut())
        .collect();
    if let Some(turn) = conversation.active_turn.as_mut() {
        linked_activities.extend(turn.activities.iter_mut());
    }
    crate::services::assistant_activity_decision::refresh_open(
        &state.db,
        &user_id,
        &id,
        linked_activities,
    )
    .await?;
    // Best effort: the transcript never fails because of the waiting list.
    let waiting = super::nyxbot::waiting(&state, &user_id, &conversation.id)
        .await
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "NyxBot waiting list unavailable");
            Vec::new()
        });
    let mut receipts: Vec<_> = rows
        .iter_mut()
        .flat_map(|m| m.activities.iter_mut())
        .filter_map(|a| a.machine.as_deref_mut())
        .collect();
    if let Some(turn) = conversation.active_turn.as_mut() {
        receipts.extend(
            turn.activities
                .iter_mut()
                .filter_map(|a| a.machine.as_deref_mut()),
        );
    }
    Box::pin(crate::services::machine_activity_service::refresh_jobs(
        &state.db, &user_id, receipts,
    ))
    .await?;
    let agents = crate::services::assistant_team_service::agents(&state.db, &user_id, true).await?;
    let agent_id = conversation.agent_id.clone();
    let cma_rows = crate::services::cma_operation::cards(&state.db, &user_id, &id).await?;
    let setup = Box::pin(crate::services::cma_operation::signin::current(
        &state.db, &cma_rows,
    ))
    .await?;
    let cma_operations = cma_rows
        .into_iter()
        .filter_map(|row| {
            let cma = row.cma?;
            let monitor_name = agents
                .iter()
                .find(|agent| agent.id == row.agent_id)
                .map(|agent| {
                    agent
                        .display_name
                        .as_deref()
                        .unwrap_or(&agent.name)
                        .to_owned()
                })
                .unwrap_or_else(|| "NyxBot".into());
            let setup = setup.as_ref().filter(|s| s.watch_id == row.id);
            Some(CmaOperationResponse {
                setup_requirement: setup.and_then(|s| s.requirement.clone()),
                setup_progress: setup.and_then(|s| s.progress),
                cma_url: crate::services::cma_operation::card_url(&cma),
                first_task: cma.first_task,
                id: row.id,
                turn_id: row.turn_id,
                service_id: row.service_id,
                kind: cma.kind,
                operation_id: row.operation_id,
                agent_id: cma.agent_id,
                agent_ref_id: cma.agent_ref_id,
                response_id: cma.response_id,
                idempotency_key: cma.idempotency_key,
                status: cma.status,
                phase: cma.phase,
                state: row.state,
                reason: row.reason,
                monitor_name,
                created_at: row.created_at,
                checked_at: cma.checked_at,
            })
        })
        .collect();
    let agent_available = agents.iter().any(|agent| {
        agent_id
            .as_deref()
            .map_or_else(|| agent.is_nyxbot(), |id| agent.id == id)
            && agent.destroyed_at.is_none()
    });
    let recovery = engine::recovery_previews(
        &state.db,
        &user_id,
        &id,
        &conversation,
        &rows,
        agent_available,
    )
    .await?;
    let chats = super::nyxbot::chats::thread_details(&state, &user_id, &[&conversation]).await?;
    let reply = conversation.active_turn.as_ref().and_then(|turn| {
        crate::services::assistant_stream_checkpoint::reply_for_snapshot(&conversation, turn)
            .cloned()
    });
    let mut conversation = ConversationResponse::from_row(
        conversation,
        features
            .iter()
            .any(|k| k == crate::services::assistant_model_policy::FLAG),
    )
    .with_agent(agent_id.as_deref(), &agents)
    .with_chat(&chats);
    conversation.project_model(&state.db, &user_id).await?;
    if let Some(turn) = conversation.active_turn.as_mut() {
        turn.reply = reply.map(Into::into);
    }
    conversation.pending_acknowledgements = acknowledgements
        .iter()
        .filter(|ack| ack.status == "pending")
        .count() as u32;
    let mut artifact_states = if artifacts_enabled {
        crate::services::generated_artifacts::delivery_states(&state.db, &user_id, &id, &rows)
            .await?
    } else {
        Default::default()
    };
    if !artifacts_enabled {
        for row in &mut rows {
            row.attachments.retain(|a| a.origin != "generated_artifact");
        }
        if let Some(turn) = conversation.active_turn.as_mut() {
            turn.attachments
                .retain(|a| a.origin != "generated_artifact");
        }
    }
    if super::login_client_context::require_first_party_human(&auth).is_ok() {
        Box::pin(crate::services::guild::owners::present(
            &state,
            &user_id,
            &mut rows,
            &mut acknowledgements,
            language,
        ))
        .await;
    }
    // Platform names in an old notice follow the same live entitlement as the current selection.
    let mut public_labels = std::collections::HashMap::new();
    for notice in rows
        .iter_mut()
        .filter_map(|row| row.turn_metadata.as_mut()?.model_policy_notice.as_mut())
    {
        if !notice.starts_with("nyxid/") {
            continue;
        }
        let label = if let Some(label) = public_labels.get(notice) {
            String::clone(label)
        } else {
            let label = match crate::services::platform_model_service::authorized_model(
                &state.db, &user_id, notice,
            )
            .await
            {
                Ok(model) => model.display_name,
                Err(
                    AppError::Forbidden(_)
                    | AppError::NotFound(_)
                    | AppError::SecurityReadinessUnavailable,
                ) => String::new(),
                Err(error) => return Err(error),
            };
            public_labels.insert(notice.clone(), label.clone());
            label
        };
        *notice = label;
    }
    let mut messages: Vec<MessageResponse> = rows.into_iter().map(Into::into).collect();
    for message in &mut messages {
        message.artifact_delivery =
            artifact_states
                .remove(&message.id)
                .map(|s| ArtifactDeliveryResponse {
                    state: s.state,
                    count: s.count,
                    recovery_available: s.recovery_available,
                    rejected: s.rejected.into_iter().map(Into::into).collect(),
                });
    }

    for message in &mut messages {
        message.recovery = recovery.get(&message.id).cloned().map(Into::into);
    }
    Box::pin(attach_automations(&state.db, &user_id, &id, &mut messages)).await;
    let ids: Vec<_> = messages.iter().map(|m| m.id.clone()).collect();
    let feedback =
        crate::services::assistant_feedback_service::states_for_messages(&state.db, &user_id, &ids)
            .await?;
    super::assistant_feedback::attach(&mut messages, feedback, |m| {
        (m.id.as_str(), &mut m.feedback)
    });
    let mut receipts: Vec<_> = messages
        .iter_mut()
        .flat_map(|m| m.activities.iter_mut())
        .filter_map(|a| a.machine.as_mut())
        .collect();
    if let Some(turn) = conversation.active_turn.as_mut() {
        receipts.extend(
            turn.activities
                .iter_mut()
                .filter_map(|a| a.machine.as_mut()),
        );
    }
    Box::pin(resolve_machine_names(&state.db, &user_id, receipts)).await?;
    let mut attachments: Vec<_> = messages
        .iter_mut()
        .flat_map(|m| m.attachments.iter_mut())
        .collect();
    if let Some(turn) = conversation.active_turn.as_mut() {
        attachments.extend(turn.attachments.iter_mut());
    }
    Box::pin(mark_expired_attachments(&state.db, &user_id, attachments)).await?;
    let stale_updates =
        acknowledgements::automation_updates_stale_map(&state.db, &user_id, &acknowledgements)
            .await?;
    let approval_history: Vec<ChatApprovalResponse> =
        approvals.into_iter().map(Into::into).collect();
    Ok(Json(HistoryResponse {
        workspace_cards: query.before_seq.is_none().then_some(workspace_cards),
        cma_operations,
        conversation,
        acknowledgements: acknowledgements
            .into_iter()
            .map(|row| {
                let stale = stale_updates.get(&row.id).copied().unwrap_or(false);
                AcknowledgementResponse::for_history(row, &auth, language)
                    .with_automation_stale(stale)
            })
            .collect(),
        approvals: approval_history
            .iter()
            .filter(|row| row.status == "pending" && row.expires_at > Utc::now())
            .cloned()
            .collect(),
        approval_history,
        waiting,
        messages,
        before_seq,
    }))
}

/// Refresh one failed reply's recovery decision before any execution attempt.
pub async fn recovery(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, message_id)): Path<(String, String)>,
) -> AppResult<Json<RecoveryResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    let preview = engine::recovery_for_message(&state.db, &user_id, &id, &message_id).await?;
    Ok(Json(preview.into()))
}

#[derive(Serialize)]
pub struct CheckpointActionResponse {
    pub label: String,
    pub turn_id: String,
}

/// The working context a conversation would resume from: its durable
/// checkpoint (absent until a turn settles after checkpoints shipped) plus
/// the live turn's running actions. Metadata and bounded excerpts only.
#[derive(Serialize)]
pub struct ContextResponse {
    pub conversation_id: String,
    pub agent_id: Option<String>,
    pub binding_state: &'static str,
    pub session_input_chars: Option<u32>,
    pub reset_reason: Option<String>,
    pub reset_at: Option<DateTime<Utc>>,
    pub active_turn_id: Option<String>,
    pub pending_actions: Vec<String>,
    pub checkpoint: Option<CheckpointResponse>,
}

#[derive(Serialize)]
pub struct CheckpointResponse {
    pub turn_id: String,
    pub status: String,
    pub error_code: Option<String>,
    pub goal: Option<String>,
    pub completed_actions: Vec<CheckpointActionResponse>,
    pub failed_actions: Vec<CheckpointActionResponse>,
    pub output: Option<String>,
    pub last_successful_turn_id: Option<String>,
    pub last_successful_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

impl From<crate::models::assistant_checkpoint::AssistantCheckpoint> for CheckpointResponse {
    fn from(row: crate::models::assistant_checkpoint::AssistantCheckpoint) -> Self {
        let actions = |actions: Vec<crate::models::assistant_checkpoint::CheckpointAction>| {
            actions
                .into_iter()
                .map(|action| CheckpointActionResponse {
                    label: action.label,
                    turn_id: action.turn_id,
                })
                .collect()
        };
        Self {
            turn_id: row.turn_id,
            status: row.status,
            error_code: row.error_code,
            goal: row.goal,
            completed_actions: actions(row.completed_actions),
            failed_actions: actions(row.failed_actions),
            output: row.output,
            last_successful_turn_id: row.last_successful_turn_id,
            last_successful_at: row.last_successful_at,
            updated_at: row.updated_at,
        }
    }
}

impl From<engine::CheckpointSummary> for ContextResponse {
    fn from(summary: engine::CheckpointSummary) -> Self {
        Self {
            active_turn_id: engine::live_turn(&summary.conversation, Utc::now())
                .map(|turn| turn.turn_id.clone()),
            conversation_id: summary.conversation.id,
            agent_id: summary.conversation.agent_id,
            binding_state: summary.binding_state,
            session_input_chars: match summary.conversation.nyxagent_session_id.as_ref() {
                None => Some(0),
                Some(session) => summary
                    .conversation
                    .nyxagent_instruction_binding
                    .filter(|binding| &binding.session_id == session)
                    .and_then(|binding| binding.session_input_chars),
            },
            reset_reason: summary.conversation.context_reset_reason,
            reset_at: summary.conversation.context_reset_at,
            pending_actions: summary.pending_actions,
            checkpoint: summary.checkpoint.map(Into::into),
        }
    }
}

pub async fn context(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<ContextResponse>> {
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    let summary = engine::checkpoint_summary(&state.db, &user_id, &id).await?;
    Ok(Json(summary.into()))
}

/// The owner's explicit context reset; 409 `turn_active` while a turn runs.
pub async fn reset_context(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<ContextResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    engine::reset_context(&state.db, &user_id, &id).await?;
    let summary = engine::checkpoint_summary(&state.db, &user_id, &id).await?;
    Ok(Json(summary.into()))
}
/// An image a tool returned during one of the owner's turns. Only verified
/// raster types are ever stored, and they are served inline with nosniff.
pub async fn attachment(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, attachment_id)): Path<(String, String)>,
) -> AppResult<Response> {
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    engine::require_public_conversation(&id)?;
    auth.ensure_live_assistant_turn(&state.db, "assistant.attachment")
        .await?;
    if Uuid::parse_str(&attachment_id).is_err() {
        return Err(AppError::NotFound("Attachment not found".into()));
    }
    let read = engine::read_attachment_for_caller(
        &state.db,
        &state.encryption_keys,
        &user_id,
        &id,
        &attachment_id,
        auth.assistant_chat
            .as_ref()
            .map(|chat| chat.conversation_id.as_str()),
    )
    .await?;
    let (content_type, bytes) = match read {
        engine::AttachmentRead::Legacy(kind, bytes) => (kind, bytes),
        engine::AttachmentRead::Generated(read) => return generated_response(read),
    };
    let mut response = bytes::Bytes::from_owner(bytes).into_response();
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-type", content_type.as_str()),
        ("cache-control", "private, no-store"),
        ("x-content-type-options", "nosniff"),
        ("content-disposition", "inline"),
        ("content-security-policy", "default-src 'none'; sandbox"),
    ] {
        headers.insert(
            name,
            value
                .parse()
                .map_err(|_| AppError::Internal("Invalid attachment header".into()))?,
        );
    }
    Ok(response)
}
fn generated_response(
    read: crate::services::generated_artifacts::GeneratedRead,
) -> AppResult<Response> {
    let kind = if read.inline { "inline" } else { "attachment" };
    let safe = crate::services::generated_artifacts::sandbox::filename(&read.filename, 0);
    let ascii: String = safe
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_ ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let disposition = format!(
        "{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        urlencoding::encode(&safe)
    );
    axum::http::Response::builder()
        .status(200)
        .header(
            "content-type",
            if read.inline {
                read.content_type.as_str()
            } else {
                "application/octet-stream"
            },
        )
        .header("content-length", read.bytes.len().to_string())
        .header("content-disposition", disposition)
        .header("cache-control", "private, no-store")
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "default-src 'none'; sandbox")
        .body(axum::body::Body::from(bytes::Bytes::from_owner(read)))
        .map_err(|_| AppError::Internal("Invalid attachment response".into()))
}
pub async fn artifact_delivery(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, message_id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> AppResult<Json<Value>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let user = auth.user_id.to_string();
    let features = engine::require_enabled_features(&state.db, &user).await?;
    if !features.iter().any(|key| {
        key == crate::services::feature_flag_service::ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY
    }) {
        return Err(AppError::NotFound("Assistant route not found.".into()));
    }
    if !body.is_empty() {
        return Err(AppError::BadRequest(
            "Artifact recovery requires an empty body".into(),
        ));
    }
    let row = engine::get_public(&state.db, &user, &id).await?;
    if row.active_turn.is_some() {
        return Err(AppError::AssistantTurnActive);
    }
    crate::services::generated_artifacts::preflight(&state.db, &user, &id, &message_id).await?;
    crate::services::generated_artifacts::audit_recovery_request(
        &state.db,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        true,
    )
    .await;
    crate::services::generated_artifacts::recover(
        &state.db,
        &state.encryption_keys,
        &user,
        &id,
        &message_id,
    )
    .await?;
    Ok(Json(json!({"status":"materialized"})))
}
#[derive(Serialize)]
struct AutomationReviewScheduleResponse {
    kind: String,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    expression: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    amount: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<crate::models::trigger_schedule::IntervalUnit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_runs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grace_seconds: Option<u32>,
}

impl From<crate::models::assistant_acknowledgement::AutomationReviewSchedule>
    for AutomationReviewScheduleResponse
{
    fn from(row: crate::models::assistant_acknowledgement::AutomationReviewSchedule) -> Self {
        Self {
            kind: row.kind,
            description: row.description,
            expression: row.expression,
            timezone: row.timezone,
            amount: row.amount,
            unit: row.unit,
            anchor: row.anchor,
            at: row.at,
            start: row.start,
            end: row.end,
            max_runs: row.max_runs,
            grace_seconds: row.grace_seconds,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AutomationReviewDeliverToResponse {
    Thread,
    Notification,
    Chat {
        chat_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        platform: Option<String>,
    },
}

impl From<crate::models::assistant_acknowledgement::AutomationReviewDeliverTo>
    for AutomationReviewDeliverToResponse
{
    fn from(row: crate::models::assistant_acknowledgement::AutomationReviewDeliverTo) -> Self {
        match row {
            crate::models::assistant_acknowledgement::AutomationReviewDeliverTo::Thread => {
                Self::Thread
            }
            crate::models::assistant_acknowledgement::AutomationReviewDeliverTo::Notification => {
                Self::Notification
            }
            crate::models::assistant_acknowledgement::AutomationReviewDeliverTo::Chat {
                chat_id,
                label,
                platform,
            } => Self::Chat {
                chat_id,
                label,
                platform,
            },
        }
    }
}

#[derive(Serialize)]
struct AutomationReviewStateResponse {
    label: String,
    status: crate::models::trigger::TriggerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule: Option<AutomationReviewScheduleResponse>,
    overlap: crate::models::trigger_schedule::OverlapPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_policy: Option<crate::models::trigger_schedule::ThreadPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instruction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deliver_to: Option<AutomationReviewDeliverToResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation_policy: Option<crate::models::trigger_schedule::ConfirmationPolicy>,
}

impl From<crate::models::assistant_acknowledgement::AutomationReviewState>
    for AutomationReviewStateResponse
{
    fn from(row: crate::models::assistant_acknowledgement::AutomationReviewState) -> Self {
        Self {
            label: row.label,
            status: row.status,
            schedule: row.schedule.map(Into::into),
            overlap: row.overlap,
            agent_id: row.agent_id,
            agent_name: row.agent_name,
            thread_policy: row.thread_policy,
            instruction: row.instruction,
            deliver_to: row.deliver_to.map(Into::into),
            confirmation_policy: row.confirmation_policy,
        }
    }
}

#[derive(Serialize)]
struct AutomationUpdateReviewResponse {
    trigger_id: String,
    source: crate::models::trigger_schedule::TriggerSource,
    changed_fields: Vec<String>,
    unchanged_fields: Vec<String>,
    current: AutomationReviewStateResponse,
    proposed: AutomationReviewStateResponse,
    stale: bool,
}

impl From<crate::models::assistant_acknowledgement::AutomationUpdateReview>
    for AutomationUpdateReviewResponse
{
    fn from(row: crate::models::assistant_acknowledgement::AutomationUpdateReview) -> Self {
        Self {
            trigger_id: row.trigger_id,
            source: row.source,
            changed_fields: row.changed_fields,
            unchanged_fields: row.unchanged_fields,
            current: row.current.into(),
            proposed: row.proposed.into(),
            stale: false,
        }
    }
}

#[derive(Serialize)]
pub struct MachineContextReviewResponse {
    agent_id: String,
    node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    expected_revision: i64,
}

#[derive(Serialize)]
pub struct AcknowledgementResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_arguments: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    review_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preload_drops: Option<Value>,
    review_path: String,
    connect_own: Option<serde_json::Value>,
    creation_turn_id: Option<String>,
    /// The tool call (turn activity ID) this card or receipt belongs to.
    activity_id: Option<String>,
    authored_skill: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    automation_update: Option<AutomationUpdateReviewResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine_context: Option<MachineContextReviewResponse>,
    continuation_owner: Option<&'static str>,
    continuation_receipt_id: Option<String>,
    trigger_run_id: Option<String>,
    id: String,
    kind: String,
    status: String,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    /// `user` or `orchestrator` (a subagent's request its orchestrator decides).
    decider: String,
    decided_by: Option<String>,
    reason: Option<String>,
    /// Action cards: risk class, the access mode that asked and why.
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation: Option<crate::models::assistant_acknowledgement::ActionConfirmation>,
    service_slug: Option<String>,
    service_name: Option<String>,
    tool_name: Option<String>,
    created_at: DateTime<Utc>,
    decided_at: Option<DateTime<Utc>>,
    expires_at: DateTime<Utc>,
}
// Installed phone apps discard the private preview. Use the authenticated
// session and stored tool, even for older cards with no preview fields.
fn needs_web_review(
    card: &crate::models::assistant_acknowledgement::AssistantAcknowledgement,
    auth: &AuthUser,
) -> bool {
    auth.auth_method != crate::mw::auth::AuthMethod::Session
        && card.kind == "action"
        && acknowledgements::presentation_status(card) == "pending"
        && card
            .tool_name
            .as_deref()
            .and_then(|tool| tool.strip_prefix("nyxid__"))
            .is_some_and(crate::services::guild::requester::goals::writes)
}

const OPEN_IN_BROWSER: &str = "Open NyxID in a browser to read the whole request.";

impl AcknowledgementResponse {
    fn for_history(
        mut card: crate::models::assistant_acknowledgement::AssistantAcknowledgement,
        auth: &AuthUser,
        language: &str,
    ) -> Self {
        if needs_web_review(&card, auth) {
            let instruction = match language {
                "zh-TW" | "zh-Hant" | "zh-HK" => "請在瀏覽器中開啟 NyxID，閱讀完整請求。",
                _ if language.starts_with("zh") => "请在浏览器中打开 NyxID，阅读完整请求。",
                _ => OPEN_IN_BROWSER,
            };
            card.summary = format!("{instruction} {}", card.summary);
            card.tool_name = None;
        }
        card.into()
    }

    fn with_automation_stale(mut self, stale: bool) -> Self {
        if let Some(review) = self.automation_update.as_mut() {
            review.stale = stale;
        }
        self
    }
}
impl From<crate::models::assistant_acknowledgement::AssistantAcknowledgement>
    for AcknowledgementResponse
{
    fn from(mut row: crate::models::assistant_acknowledgement::AssistantAcknowledgement) -> Self {
        let mandatory = acknowledgements::mandatory_confirmation(&row);
        if let Some(confirmation) = &mut row.confirmation {
            confirmation.mandatory = mandatory;
            confirmation.workspace_label = None;
        }
        let status = acknowledgements::presentation_status(&row).to_owned();
        let mut review_ids: Vec<String> = row.service_id.iter().cloned().collect();
        review_ids.extend(row.requested_skill_id.iter().cloned());
        if let Some(skills) = &row.skill_selection {
            review_ids.extend(skills.skills.iter().map(|p| p.skill_id.clone()));
        }
        if let Some(ops) = &row.operation_selection {
            review_ids.extend(ops.endpoint_ids.iter().cloned());
        }
        Self {
            workspace_arguments:None,
            review_ids,
            preload_drops: None,
            review_path: crate::services::assistant_links::AssistantPage::ReviewCard { conversation: &row.conversation_id, card: &row.id }.path(),
            creation_turn_id: row.creation_turn_id,
            activity_id: row.activity_id,
            continuation_owner: (row.continuation_receipt_id.is_some()
                || row.authored_skill.is_some()
                || row.automation_work.is_some()
                || row.machine_context.is_some())
            .then_some("server"),
            authored_skill: row.authored_skill.map(|s| json!({"agent_id":s.agent_id,"proposal_id":s.proposal_id,"revision":s.revision,"skills_revision":s.skills_revision})),
            automation_update: row.automation_update.map(Into::into),
            machine_context: row.machine_context.map(|action| MachineContextReviewResponse {
                agent_id: action.agent_id,
                node_id: action.node_id,
                mode: action.selection.mode,
                expected_revision: action.selection.expected_revision,
            }),
            continuation_receipt_id: row.continuation_receipt_id,
            id: row.id,
            kind: row.kind,
            status,
            summary: row.summary,
            link: row.link,
            trigger_run_id: row.trigger_run_id,
            decider: row.decider,
            decided_by: row.decided_by,
            reason: row.reason,
            confirmation: row.confirmation,
            connect_own: row.connect_own,
            service_slug: row.service_slug,
            service_name: row.service_name,
            tool_name: row.tool_name,
            created_at: row.created_at,
            decided_at: row.decided_at,
            expires_at: row.expires_at,
        }
    }
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Deny,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcknowledgementDecision {
    decision: Decision,
    #[serde(default)]
    accept_reduced_scope: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreationReview {
    review: Option<String>,
}

pub(crate) async fn creation_consent(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    Path((id, ack_id)): Path<(String, String)>,
    Json(body): Json<CreationReview>,
) -> AppResult<impl IntoResponse> {
    use crate::services::{audit_service::AuditActor, oauth_app_consent::card};
    engine::require_public_conversation(&id)?;
    let browser = super::oauth_app_consent::browser(&state, &auth, &headers)?;
    engine::require_enabled(&state.db, &auth.user_id.to_string()).await?;
    let private = [(axum::http::header::CACHE_CONTROL, "no-store")];
    if let Some(token) = body.review {
        let actor = AuditActor::from_auth_user(&auth);
        let (row, press) = Box::pin(card::allow_card(
            &state, browser, &id, &ack_id, &token, &actor,
        ))
        .await?;
        acknowledgements::audit_decision(&state.db, &actor, &row).await;
        Ok(super::oauth_app_consent::finish(
            &state,
            &auth,
            press,
            (private, Json(AcknowledgementResponse::from(row))).into_response(),
        )
        .await)
    } else {
        let review = Box::pin(card::prepare_card(&state, browser, &id, &ack_id)).await?;
        Ok((private, Json(review)).into_response())
    }
}

pub async fn decide_acknowledgement(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, ack_id)): Path<(String, String)>,
    Json(body): Json<AcknowledgementDecision>,
) -> AppResult<Json<AcknowledgementResponse>> {
    engine::require_public_conversation(&id)?;
    let user = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user).await?;
    {
        let card = state
            .db
            .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
                crate::models::assistant_acknowledgement::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&ack_id,"user_id":&user,"conversation_id":&id})
            .await?
            .ok_or_else(|| AppError::NotFound("Acknowledgement not found".into()))?;
        if matches!(body.decision, Decision::Allow) && needs_web_review(&card, &auth) {
            return Err(AppError::Forbidden(OPEN_IN_BROWSER.into()));
        }
        if card.authored_skill.is_some()
            || card.continuation_receipt_id.is_some()
            || card.machine_context.is_some()
            || acknowledgements::mandatory_confirmation(&card).is_some()
        {
            super::login_client_context::require_first_party_human(&auth)?;
        }
        if card.authored_skill.is_some() {
            let (card, drops) =
                Box::pin(super::assistant_agent_learning::decide_authored_with_scope(
                    &state,
                    &auth,
                    card,
                    matches!(body.decision, Decision::Allow),
                    body.accept_reduced_scope,
                ))
                .await?;
            let mut response = AcknowledgementResponse::from(card);
            response.preload_drops = drops;
            return Ok(Json(response));
        }
        if card.machine_context.is_some() && matches!(body.decision, Decision::Allow) {
            let row = Box::pin(super::machine_access::decide_and_apply_human_context(
                &state, &auth, &id, card,
            ))
            .await?;
            return Ok(Json(row.into()));
        }
    }
    let row = acknowledgements::decide(
        &state.db,
        &user,
        &id,
        &ack_id,
        matches!(body.decision, Decision::Allow),
    )
    .await?;
    acknowledgements::audit_decision(
        &state.db,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        &row,
    )
    .await;
    // A user decision on a subagent's request resumes the subagent.
    if row.decider == "orchestrator" && row.invocation_id.is_none() {
        super::assistant_team::permission_decided(&state, &user, &row).await;
    }
    if matches!(body.decision, Decision::Deny) {
        Box::pin(super::assistant_team::owner_denial_decided(
            &state, &user, &row,
        ))
        .await;
    }
    Ok(Json(row.into()))
}

/// Retired conversation consent mode. Kept so older clients get a
/// stable, explicit answer instead of a 404.
pub async fn change_access_mode(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(_id): Path<String>,
) -> AppResult<Response> {
    engine::require_enabled(&state.db, &auth.user_id.to_string()).await?;
    Ok((
        StatusCode::GONE,
        Json(json!({
            "error": "access_mode_retired",
            "message": "Conversation consent modes were retired. Change the permission mode in NyxBot settings or the composer.",
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameRequest {
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequest {
    model: String,
    #[serde(default, deserialize_with = "super::assistant_team::present")]
    reasoning_effort: Option<Option<String>>,
}

pub(super) async fn reasoning_patch(
    state: &AppState,
    auth: &AuthUser,
    model: Option<&str>,
    effort: Option<Option<String>>,
) -> crate::services::assistant_nyxagent_model_cache::ReasoningPatch {
    let models = if model.is_some_and(engine::valid_legacy_model)
        || (model.is_none() && matches!(effort, Some(Some(_))))
    {
        live_model_info(state, auth, Some(SERVER_TURN_POLICY), &mut None)
            .await
            .unwrap_or_default()
    } else {
        vec![]
    };
    crate::services::assistant_nyxagent_model_cache::ReasoningPatch { models, effort }
}

pub async fn change_model(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<ModelRequest>,
) -> AppResult<Json<ConversationResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    let features = engine::require_enabled_features(&state.db, &owner).await?;
    let artifacts_enabled = features.iter().any(|key| {
        key == crate::services::feature_flag_service::ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY
    });
    engine::require_public_conversation(&id)?;
    require_available_model(&state, &auth, &body.model).await?;
    let reasoning = reasoning_patch(&state, &auth, Some(&body.model), body.reasoning_effort).await;
    let (before, old_effort, row) =
        engine::change_model_settings(&state.db, &owner, &id, &body.model, reasoning).await?;
    if row.reasoning_effort != old_effort {
        let _ = crate::services::audit_service::log_actor_event(
            state.db.clone(),
            &crate::services::audit_service::AuditActor::from_auth_user(&auth),
            "assistant_reasoning_changed",
            Some(json!({"scope":"conversation","conversation_id":row.id,
            "agent_id":row.agent_id,"old":old_effort,"new":row.reasoning_effort})),
        )
        .await;
    }
    engine::audit_model_change(
        &state.db,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        &row,
        &before,
    )
    .await;
    Ok(Json(
        ConversationResponse::from_row(
            row,
            features
                .iter()
                .any(|k| k == crate::services::assistant_model_policy::FLAG),
        )
        .with_artifacts(artifacts_enabled),
    ))
}
pub async fn rename(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<RenameRequest>,
) -> AppResult<Json<ConversationResponse>> {
    let user_id = auth.user_id.to_string();
    let features = engine::require_enabled_features(&state.db, &user_id).await?;
    let artifacts_enabled = features.iter().any(|key| {
        key == crate::services::feature_flag_service::ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY
    });
    let row = engine::rename(&state.db, &user_id, &id, &body.title).await?;
    // The same shape as the index row, so a rename never drops the agent.
    let agents = crate::services::assistant_team_service::agents(&state.db, &user_id, true).await?;
    let counts =
        acknowledgements::pending_counts(&state.db, &user_id, std::slice::from_ref(&row.id))
            .await?;
    let count = counts.get(&row.id).copied().unwrap_or(0);
    let agent_id = row.agent_id.clone();
    let chats = super::nyxbot::chats::thread_details(&state, &user_id, &[&row]).await?;
    let mut dto = ConversationResponse::from_row(
        row,
        features
            .iter()
            .any(|k| k == crate::services::assistant_model_policy::FLAG),
    )
    .with_artifacts(artifacts_enabled)
    .with_agent(agent_id.as_deref(), &agents)
    .with_chat(&chats);
    dto.project_model(&state.db, &user_id).await?;
    dto.pending_acknowledgements = count;
    let receipts = dto
        .active_turn
        .iter_mut()
        .flat_map(|t| t.activities.iter_mut())
        .filter_map(|a| a.machine.as_mut())
        .collect();
    Box::pin(resolve_machine_names(&state.db, &user_id, receipts)).await?;
    Ok(Json(dto))
}
pub async fn stop(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    engine::require_public_conversation(&id)?;
    let target = engine::get(&state.db, &user_id, &id).await?;
    if target.guild_run_id.is_some() {
        super::login_client_context::require_first_party_human(&auth)?;
    }
    use crate::models::assistant_conversation::GallerySkillState;
    let target = if crate::services::assistant_skill_templates::launch(&target)
        .is_some_and(|launch| launch.state() == GallerySkillState::Queued)
    {
        if crate::services::assistant_skill_templates::cancel_queued(&state.db, &target).await? {
            return Ok(StatusCode::NO_CONTENT);
        }
        engine::get_public(&state.db, &user_id, &id).await?
    } else {
        target
    };
    let stopped = engine::request_stop_row_target(&state.db, &target).await?;
    if crate::services::execution_permission_dispatch::proposals::retained_turn(&target) {
        let Some(row) = stopped else {
            return Ok(StatusCode::NO_CONTENT);
        };
        let turn = row
            .active_turn
            .as_ref()
            .ok_or(AppError::AssistantTurnRequired)?;
        // Settlement may already have admitted a successor. Cleanup remains
        // scoped to this authenticated original turn in both update outcomes.
        engine::force_stop(&state.db, &user_id, &id, &turn.turn_id).await?;
        #[cfg(test)]
        crate::services::execution_permission_dispatch::proposals::resume_boundary(
            &state.db,
            &row,
            "before_retained_stop_cleanup",
        )
        .await;
        crate::services::async_service_operation::cancel_turn(
            &state.db,
            &user_id,
            &id,
            &turn.turn_id,
        )
        .await?;
        crate::services::machine_service::cancel_turn(&state, &user_id, &id, turn).await?;
        survivor::cancel(&state, &row).await;
        return Ok(StatusCode::NO_CONTENT);
    }
    if let Some(row) = stopped.as_ref().filter(|row| {
        row.active_turn
            .as_ref()
            .is_some_and(|turn| turn.restart_admission.is_some())
    }) {
        let state = state.clone();
        let row = row.clone();
        state
            .shutdown
            .clone()
            .spawn(async move { survivor::cancel(&state, &row).await });
    }
    match if target.automation_v2 {
        engine::StopTarget::Scoped(stopped.map(Box::new))
    } else {
        engine::StopTarget::Legacy
    } {
        engine::StopTarget::Scoped(snapshot) => {
            super::mcp_transport::async_operations::drain_cancellations(&state, &user_id, &id)
                .await?;
            crate::services::machine_service::cancel_unrelated(
                &state,
                &user_id,
                &id,
                snapshot.as_deref(),
            )
            .await?;
            if let Some(snapshot) = snapshot {
                let descendants = crate::services::trigger_schedule::continuation::stopped_targets(
                    &state.db, &snapshot,
                )
                .await?;
                super::trigger_scheduler::cancel_transports(&state, &descendants).await?;
            }
        }
        engine::StopTarget::Legacy => {
            super::mcp_transport::async_operations::cancel_conversation(&state, &user_id, &id)
                .await?;
            super::machine_cancel::conversation(&state, &user_id, &id).await?;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    request: Request<Body>,
) -> AppResult<StatusCode> {
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    let target = engine::get_public(&state.db, &user_id, &id).await?;
    // Preserve the existing voice live-slot rule before recording a stop. The
    // delete service repeats this check in its transaction for race safety.
    if state
        .db
        .collection::<mongodb::bson::Document>(
            crate::models::assistant_voice_session::COLLECTION_NAME,
        )
        .find_one(doc! {"user_id": &user_id, "conversation_id": &id, "live_slot": true})
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "End the voice call before deleting this conversation".into(),
        ));
    }
    // Deletion is an explicit Stop followed by removal. Stop every related
    // hidden voice thread as well; workers that settle later see a missing row
    // and quietly become no-ops.
    let mut related = vec![target];
    let mut child_cursor = state
        .db
        .collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find(doc! {"user_id": &user_id, "voice_parent_conversation_id": &id})
        .await?;
    while let Some(child) = child_cursor.next().await {
        related.push(child?);
    }
    for row in &related {
        if let Some(stopped) = engine::request_stop_row_target(&state.db, row).await? {
            survivor::cancel(&state, &stopped).await;
        } else if row.stopped_window.is_some() {
            survivor::cancel(&state, row).await;
        }
        super::mcp_transport::async_operations::cancel_conversation(&state, &user_id, &row.id)
            .await?;
        super::machine_cancel::conversation(&state, &user_id, &row.id).await?;
    }
    let mut credentials_by_id = HashMap::new();
    for member in &related {
        if let Some(credential) = credentials::load_for_conversation(
            &state.db,
            &state.encryption_keys,
            &user_id,
            &member.id,
        )
        .await?
        {
            credentials_by_id.insert(member.id.clone(), credential);
        }
    }
    let rows = engine::delete(&state.db, &user_id, &id).await?;
    for row in &rows {
        crate::services::assistant_invocation_service::cancel_deleted_conversation(
            &state, &user_id, &row.id,
        )
        .await?;
    }
    let policy = request.extensions().get::<BillingRoutePolicy>().copied();
    for row in rows {
        let Some(session_id) = row.nyxagent_session_id.clone() else {
            continue;
        };
        let credential = credentials_by_id.remove(&row.id);
        let state = state.clone();
        let auth = auth.clone();
        crate::services::shutdown::process().spawn(async move {
            let result: AppResult<()> = async {
                if let Some(credential) = credential
                    && credential.api_key_id == row.credential_api_key_id
                {
                    let response = proxy(
                        &state,
                        &auth,
                        &credential,
                        "DELETE",
                        &format!("v1/sessions/{session_id}"),
                        None,
                        None,
                        policy,
                    )
                    .await?;
                    if !response.status().is_success() {
                        return Err(AppError::Internal("Session delete failed".into()));
                    }
                }
                Ok(())
            }
            .await;
            if result.is_err() {
                tracing::debug!("NyxAgent session deletion unavailable; local transcript deleted");
            }
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Clone, Serialize)]
pub struct ModelResponse {
    #[serde(flatten)]
    reasoning: Option<crate::services::assistant_nyxagent_model_cache::Reasoning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_order: Option<usize>,
    id: String,
    label: String,
    available: bool,
    #[serde(skip)]
    inference_credential: Option<InferenceCredential>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_modalities: Option<Vec<String>>,
}
#[cfg(test)]
use crate::services::assistant_nyxagent_model_cache::MODELS;
use crate::services::assistant_nyxagent_model_cache::{InferenceCredential, ModelInfo};
impl From<ModelInfo> for ModelResponse {
    fn from(row: ModelInfo) -> Self {
        Self {
            policy_order: None,
            id: row.id,
            label: row.label,
            available: row.available,
            inference_credential: row.inference_credential,
            description: row.description,
            input_modalities: row.input_modalities,
            reasoning: row.reasoning,
        }
    }
}
impl From<ModelResponse> for ModelInfo {
    fn from(row: ModelResponse) -> Self {
        Self {
            id: row.id,
            label: row.label,
            available: row.available,
            inference_credential: row.inference_credential,
            description: row.description,
            input_modalities: row.input_modalities,
            reasoning: row.reasoning,
        }
    }
}

#[cfg(test)]
fn model_response(row: &Value) -> Option<ModelResponse> {
    ModelInfo::parse(row).map(ModelResponse::from)
}

/// The models NyxAgent currently offers this owner, or `None` when its list
/// cannot be read. Successes and failures are cached per owner for a minute:
/// repeated UI polls must not hammer an unavailable upstream. Availability follows the
/// owner's assistant credential, so owners never share an entry.
pub(crate) async fn live_models(
    state: &AppState,
    auth: &AuthUser,
    policy: Option<BillingRoutePolicy>,
) -> Option<Vec<ModelResponse>> {
    live_model_info(state, auth, policy, &mut None)
        .await
        .map(|rows| rows.into_iter().map(ModelResponse::from).collect())
}

async fn metadata_credential(state: &AppState, auth: &AuthUser) -> AppResult<AssistantCredential> {
    credentials::load_existing(&state.db, &state.encryption_keys, &auth.user_id.to_string())
        .await?
        .ok_or_else(|| AppError::NotFound("Assistant credential not provisioned".into()))
}

async fn live_model_info(
    state: &AppState,
    auth: &AuthUser,
    policy: Option<BillingRoutePolicy>,
    slot: &mut Option<AssistantCredential>,
) -> Option<Vec<ModelInfo>> {
    let user_id = auth.user_id.to_string();
    crate::services::assistant_nyxagent_model_cache::load(&state.db, &user_id, async {
        let credential = match slot {
            Some(credential) => credential,
            None => slot.insert(metadata_credential(state, auth).await?),
        };
        proxy(
            state,
            auth,
            credential,
            "GET",
            "v1/models?include_capabilities=true",
            None,
            None,
            policy,
        )
        .await
    })
    .await
}

/// Return the logical offering for a validated platform selection. Only
/// legacy profiles tolerate an unreachable NyxAgent model list.
pub(crate) async fn require_available_model(
    state: &AppState,
    auth: &AuthUser,
    model: &str,
) -> AppResult<Option<String>> {
    use crate::services::assistant_platform_model as adapter;
    if crate::services::assistant_model_policy::automatic(model) {
        return if crate::services::assistant_model_policy::active(
            &state.db,
            &auth.user_id.to_string(),
        )
        .await?
        {
            Ok(None)
        } else {
            Err(AppError::AssistantModelUnavailable)
        };
    }
    if !engine::valid_model(model) {
        return Err(AppError::AssistantModelUnavailable);
    }
    if model.starts_with("nyxid/") {
        let agent = crate::services::assistant_team_service::ensure_nyxbot(
            &state.db,
            &auth.user_id.to_string(),
        )
        .await?;
        crate::services::assistant_platform_model::validate_selection(
            &state.db,
            &auth.user_id.to_string(),
            &agent,
            model,
            false,
        )
        .await?;
        let person = auth.user_id.to_string();
        let offering = if adapter::own::is_own(model) {
            adapter::selected_manifest(state, &person, model).await?;
            None
        } else {
            let plan = adapter::selection_plan(state, &person, model).await?;
            adapter::manifest(&plan, state.config.llm_max_body_size)?;
            Some(plan.offering.id)
        };
        if !platform_bridge_ready(state, auth).await {
            return Err(AppError::AssistantModelUnavailable);
        }
        return Ok(offering);
    }
    // The same metered proxy classification as the models route itself.
    match live_models(state, auth, Some(SERVER_TURN_POLICY)).await {
        Some(rows) if !rows.iter().any(|row| row.id == model && row.available) => {
            Err(AppError::AssistantModelUnavailable)
        }
        _ => Ok(None),
    }
}

pub(crate) async fn platform_bridge_ready(state: &AppState, auth: &AuthUser) -> bool {
    let lookup = async {
        let credential = credentials::load_existing(
            &state.db,
            &state.encryption_keys,
            &auth.user_id.to_string(),
        )
        .await?
        .ok_or(AppError::AssistantModelUnavailable)?;
        let response = proxy(
            state,
            auth,
            &credential,
            "GET",
            "v1/capabilities",
            None,
            None,
            Some(crate::services::assistant_platform_model::CAPABILITY_POLICY),
        )
        .await?;
        if !response.status().is_success() {
            return Err(AppError::AssistantModelUnavailable);
        }
        let bytes = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .map_err(|_| AppError::AssistantModelUnavailable)?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| AppError::AssistantModelUnavailable)?;
        Ok::<_, AppError>(crate::services::assistant_platform_model::bridge_ready(
            &value,
        ))
    };
    tokio::time::timeout(Duration::from_secs(5), lookup)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
}

pub async fn models(
    State(state): State<AppState>,
    auth: AuthUser,
    request: Request<Body>,
) -> AppResult<Json<Vec<ModelResponse>>> {
    let user_id = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user_id).await?;
    let policy = request.extensions().get::<BillingRoutePolicy>().copied();
    use crate::services::assistant_model_policy as policies;
    let rows = if policies::active(&state.db, &user_id).await? {
        super::login_client_context::require_first_party_human(&auth)?;
        #[derive(Deserialize)]
        struct Context {
            agent_id: Option<String>,
            conversation_id: Option<String>,
        }
        let Query(context) = Query::<Context>::try_from_uri(request.uri())
            .map_err(|_| AppError::BadRequest("Invalid model selection context".into()))?;
        let owner = match (context.agent_id, context.conversation_id) {
            (Some(id), None) => {
                crate::services::assistant_team_service::agent(&state.db, &user_id, &id)
                    .await?
                    .user_id
            }
            (None, Some(id)) => {
                let row = engine::get_public(&state.db, &user_id, &id).await?;
                crate::services::assistant_team_service::agent_for_conversation(&state.db, &row)
                    .await?
                    .user_id
            }
            (None, None) => user_id.clone(),
            _ => {
                return Err(AppError::BadRequest(
                    "Choose one model selection context".into(),
                ));
            }
        };
        Some(policies::for_agent(&state.db, &user_id, &owner).await?)
    } else {
        None
    };
    // Only the caller that actually refreshed the list has a credential.
    // Cache hits and concurrent followers schedule no background work.
    let mut credential = None;
    let live = live_model_info(&state, &auth, policy, &mut credential).await;
    if credential.is_some()
        && live.is_some()
        && engine::restart_enabled(&state.db, &user_id)
        && super::login_client_context::require_first_party_human(&auth).is_ok()
        && policy == Some(crate::services::assistant_platform_model::CAPABILITY_POLICY)
    {
        // Discovery is optional. Never delay the model list on capability I/O.
        let background = state.clone();
        state.shutdown.spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                box_nyxagent_future(|| {
                    discover_deployment(
                        &background,
                        &auth,
                        policy,
                        crate::services::assistant_nyxagent_runtime::CapabilityLookup::Warmup,
                        &mut credential,
                    )
                }),
            )
            .await;
        });
    }
    let mut models: Vec<_> = live
        .map(|rows| rows.into_iter().map(ModelResponse::from).collect())
        .unwrap_or_else(|| {
            vec![ModelResponse {
                reasoning: None,
                policy_order: None,
                id: engine::DEFAULT_MODEL.into(),
                label: "Default model".into(),
                available: true,
                inference_credential: None,
                description: None,
                input_modalities: None,
            }]
        });
    if let Some(rows) = rows {
        models.retain(|row| policies::allowed(&rows, &row.id));
        if let Some(list) = rows.iter().find_map(|row| row.allowed_models.as_ref()) {
            for row in &mut models {
                row.policy_order = list.iter().position(|id| id == &row.id);
            }
            models.sort_by_key(|row| row.policy_order);
        }
        models.insert(
            0,
            ModelResponse {
                reasoning: None,
                policy_order: None,
                id: policies::AUTO.into(),
                label: "Auto".into(),
                available: true,
                inference_credential: None,
                description: None,
                input_modalities: None,
            },
        );
    }
    Ok(Json(models))
}

// Fresh request: no caller query, Authorization, Cookie, debug capture, or other
// headers cross the boundary. Only the route's egress classification is retained.
#[allow(clippy::too_many_arguments)]
async fn proxy(
    state: &AppState,
    auth: &AuthUser,
    credential: &AssistantCredential,
    method: &str,
    path: &str,
    body: Option<Value>,
    turn_id: Option<&str>,
    policy: Option<BillingRoutePolicy>,
) -> AppResult<Response> {
    proxy_raw(
        state,
        auth,
        credential.raw_key.as_str(),
        method,
        path,
        body,
        turn_id,
        None,
        policy,
        None,
        None,
        TurnOrigin::User,
        None,
    )
    .await
}

fn subscriber_control(method: &str, path: &str) -> bool {
    if matches!(
        (method, path),
        ("GET", "v1/responses/lookup") | ("POST", "v1/responses/cancel")
    ) {
        return true;
    }
    let Some((id, operation)) = path
        .strip_prefix("v1/responses/resp_")
        .and_then(|path| path.split_once('/'))
    else {
        return false;
    };
    let Some((session, response)) = id.split_once('_') else {
        return false;
    };
    [session, response].iter().all(|part| {
        part.len() == 32
            && part
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }) && matches!((method, operation), ("GET", "events") | ("POST", "cancel"))
}

#[allow(clippy::too_many_arguments)]
async fn proxy_raw(
    state: &AppState,
    auth: &AuthUser,
    raw_key: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
    turn_id: Option<&str>,
    destination: Option<crate::services::platform_manager_contract::NyxAgentDestination>,
    policy: Option<BillingRoutePolicy>,
    turn_usage: Option<&crate::models::usage_meter::TurnUsageIdentity>,
    workspace: Option<super::proxy::WorkspaceEngine>,
    origin: TurnOrigin,
    warmup: Option<super::proxy::CapabilityWarmup>,
) -> AppResult<Response> {
    #[cfg(test)]
    if method == "GET"
        && path == "v1/responses/lookup"
        && let Ok(row) =
            crate::services::assistant_nyxagent_runtime::LOOKUP_OWNER.try_with(Clone::clone)
    {
        crate::services::execution_permission_dispatch::proposals::resume_boundary(
            &state.db,
            &row,
            "before_http_lookup_catalog",
        )
        .await;
    }
    let service = box_nyxagent_future(|| {
        assistant_service::resolve_admin_service_by_slug(&state.db, engine::SERVICE_SLUG)
    })
    .await?;
    if !engine::row_contract(Some(&service), None).valid() {
        return Err(AppError::Internal(
            "NyxAgent catalog configuration is invalid".into(),
        ));
    }
    let platform_model = if let Some(body) = body
        .as_ref()
        .filter(|v| v.get("nyxid_model_context").is_some())
    {
        let handle = body["nyxid_model_context"]["handle"]
            .as_str()
            .ok_or(AppError::AssistantModelUnavailable)?;
        let row = state.db.collection::<AssistantConversation>("assistant_conversations")
            .find_one(doc! {"user_id":auth.user_id.to_string(),"active_turn.platform_model_context":handle,
                "active_turn.stop_requested":false}).await?
            .ok_or(AppError::AssistantTurnRequired)?;
        box_nyxagent_future(|| {
            crate::services::assistant_platform_model::Orchestration::for_body(state, &row, body)
        })
        .await?
    } else {
        None
    };
    let payload = body
        .map(|body| serde_json::to_vec(&body))
        .transpose()
        .map_err(|_| AppError::Internal("Assistant request encoding failed".into()))?
        .unwrap_or_default();
    // Both parts are server-authored. Never forward the caller's URI or query.
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(path, query)| (path, Some(query)));
    let uri = query.map_or_else(
        || "/api/v1/assistant/nyxagent/turns".to_owned(),
        |query| format!("/api/v1/assistant/nyxagent/turns?{query}"),
    );
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header(
            "accept",
            if path == "v1/responses" {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(Body::from(payload))
        .map_err(|_| AppError::Internal("Assistant request encoding failed".into()))?;
    if let Some(policy) = policy {
        request.extensions_mut().insert(policy);
    }
    if let Some(warmup) = warmup {
        request.extensions_mut().insert(warmup);
    }
    if let Some(access) = workspace {
        request.extensions_mut().insert(access);
    }
    if let Some(identity) = turn_usage {
        request.extensions_mut().insert(identity.clone());
    }
    if let Some(proof) = platform_model {
        request.extensions_mut().insert(proof);
    }
    if let Some(destination) = destination {
        if turn_id.is_some() && subscriber_control(method, path) {
            request
                .extensions_mut()
                .insert(super::proxy::NyxAgentSubscriberControl);
        }
        request.extensions_mut().insert(destination);
    }
    if method == "POST" && path == "v1/responses" {
        request
            .extensions_mut()
            .insert(super::proxy::NyxAgentAdmission(origin));
    }
    let mut headers = crate::models::default_request_header::SecretHeaders::default();
    headers.push_secret((
        "authorization".into(),
        nyxid_service_adapters::SecretText::concat(&["Bearer ", raw_key]).into_zeroizing(),
    ));
    if let Some(turn_id) = turn_id {
        headers.push(("idempotency-key".into(), turn_id.into()));
    }
    let mut resolved_slug = String::new();
    box_nyxagent_future(|| {
        super::proxy::execute_admin_proxy(
            state,
            auth,
            &service.id,
            path,
            request,
            headers,
            &mut resolved_slug,
        )
    })
    .await
}

// The subscriber owns a particular engine window. Its cancellation is
// metering-only and must outlive the grant that allowed the model to run.
async fn workspace_cancel(
    db: &mongodb::Database,
    user: &str,
    usage: &crate::models::usage_meter::TurnUsageIdentity,
    key: &str,
    request: &crate::services::platform_manager_contract::NyxAgentRequest,
) -> AppResult<bool> {
    let path = request.relative_path.as_str();
    if !subscriber_control(request.method.as_str(), path)
        || !(path.ends_with("/cancel") || path == "v1/responses/lookup")
    {
        return Ok(false);
    }
    let destination = &request
        .destination
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?
        .0;
    if request.body.is_some() || destination.is_empty() || request.idempotency_key.is_empty() {
        return Err(AppError::AssistantTurnRequired);
    }
    let mut active = doc! {"active_turn.turn_id":&usage.turn_id,
    "active_turn.guild.owner_kind":"organization",
    "active_turn.restart_admission.credential_id":key,
    "active_turn.restart_admission.window.key":&request.idempotency_key,
    "active_turn.restart_admission.reattach.destination_hash":destination};
    let mut windows = vec![];
    if matches!(path, "v1/responses/cancel" | "v1/responses/lookup") {
        windows.push(
            doc! {"active_turn":null,"stopped_window.turn_id":&usage.turn_id,
            "stopped_window.window_key":&request.idempotency_key,"stopped_window.credential_id":key,
            "stopped_window.destination_hash":destination},
        );
    } else {
        let id = path
            .strip_prefix("v1/responses/")
            .and_then(|s| s.strip_suffix("/cancel"))
            .ok_or(AppError::AssistantTurnRequired)?;
        active.insert("active_turn.running_response.response_id", id);
        active.insert("active_turn.running_response.credential_api_key_id", key);
    }
    windows.push(active);
    if db
        .collection::<bson::Document>("assistant_conversations")
        .find_one(doc! {
            "_id":&usage.conversation_id,"agent_id":&usage.agent_id,"user_id":user,
            "guild_run_id":{"$type":"string"},"credential_api_key_id":key,"$or":windows
        })
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(true)
}

struct HttpNyxAgentEgress {
    organization: bool,
    state: AppState,
    auth: AuthUser,
    origin: TurnOrigin,
    turn_usage: Option<Box<crate::models::usage_meter::TurnUsageIdentity>>,
}

#[cfg(test)]
pub(crate) fn http_egress(
    state: AppState,
    auth: AuthUser,
) -> std::sync::Arc<dyn crate::services::platform_manager_contract::NyxAgentEgress> {
    std::sync::Arc::new(HttpNyxAgentEgress {
        state,
        auth,
        turn_usage: None,
        organization: false,
        origin: TurnOrigin::User,
    })
}

pub(crate) fn turn_http_egress(
    row: &AssistantConversation,
    state: AppState,
    auth: AuthUser,
) -> std::sync::Arc<dyn crate::services::platform_manager_contract::NyxAgentEgress> {
    std::sync::Arc::new(HttpNyxAgentEgress {
        state,
        auth,
        origin: row
            .active_turn
            .as_ref()
            .map_or(TurnOrigin::User, |turn| turn.origin),
        organization: row
            .active_turn
            .as_ref()
            .and_then(|t| t.guild.as_ref())
            .is_some_and(|m| !m.owner_kind.is_person()),
        turn_usage: crate::services::billing::turn_usage_identity(row),
    })
}

#[async_trait::async_trait]
impl crate::services::platform_manager_contract::NyxAgentEgress for HttpNyxAgentEgress {
    async fn resume_execution(
        &self,
        row: &AssistantConversation,
        resume: crate::services::execution_permission_dispatch::proposals::Resume,
    ) -> AppResult<Response> {
        if row.user_id != self.auth.user_id.to_string() {
            return Err(AppError::AssistantTurnRequired);
        }
        crate::services::supervisor_write::restore_resume_source(&self.state.db, row, &resume)
            .await?;
        let key = self
            .state
            .db
            .collection::<crate::models::api_key::ApiKey>("api_keys")
            .find_one(
                doc! {"_id":&row.credential_api_key_id,"user_id":&row.user_id,"is_active":true,
                "$or":[{"expires_at":null},{"expires_at":{"$gt":mongodb::bson::DateTime::now()}}]},
            )
            .await?
            .ok_or(AppError::AssistantTurnRequired)?;
        let mut auth = crate::mw::auth::api_key_auth_user(
            &self.state.db,
            &key,
            resume.source_credential_id.clone(),
            None,
            None,
        )
        .await?;
        if auth.assistant_chat.as_ref().is_none_or(|c| {
            c.conversation_id != row.id
                || c.turn_id.as_deref() != row.active_turn.as_ref().map(|t| t.turn_id.as_str())
        }) {
            return Err(AppError::AssistantTurnRequired);
        }
        let effect = resume.effect.clone();
        let independent_card = resume.independent_card_id.clone();
        crate::services::execution_permission_dispatch::RequestContext::for_resume(
            &mut auth, resume,
        )?;
        let query = if let Some(query) = &effect.query {
            format!("{query}&_nyxid_via={}", effect.connection)
        } else {
            format!("_nyxid_via={}", effect.connection)
        };
        let path = effect.path.as_str();
        // Generic MCP connections have no catalog row. Resolve their live
        // slug only to select the ordinary route; _nyxid_via still pins the
        // retained connection and the coordinator checks its full snapshot.
        let slug = if effect.endpoint.as_deref()
            == Some(crate::services::mcp_service::GENERIC_PROXY_ENDPOINT_ID)
        {
            Some(
                crate::services::user_service_service::find_user_service_by_id(
                    &self.state.db,
                    &effect.connection,
                )
                .await?
                .ok_or_else(|| AppError::NotFound("Service unavailable".into()))?
                .slug,
            )
        } else {
            None
        };
        let route = slug
            .as_ref()
            .map_or_else(|| effect.catalog.clone(), |slug| format!("s/{slug}"));
        let uri = format!(
            "/api/v1/proxy/{route}/{}?{query}",
            path.trim_start_matches('/')
        );
        let mut request = axum::http::Request::builder()
            .method(effect.method.as_str())
            .uri(uri);
        for (name, value) in &effect.headers {
            request = request.header(name, value);
        }
        if let Some(card) = independent_card {
            request = request.header(
                crate::services::assistant_service_execution::ACK_HEADER,
                card,
            );
        }
        let mut request = request
            .body(Body::from(effect.body))
            .map_err(|_| AppError::BadRequest("Invalid retained operation".into()))?;
        request.extensions_mut().insert(SERVER_TURN_POLICY);
        if let Some(slug) = slug {
            return Box::pin(super::proxy::proxy_request_by_slug_inner(
                &self.state,
                &auth,
                &slug,
                path,
                request,
                &mut String::new(),
            ))
            .await;
        }
        Box::pin(super::proxy::proxy_request_inner(
            &self.state,
            &auth,
            &effect.catalog,
            path,
            request,
            &mut String::new(),
        ))
        .await
    }

    async fn model_image_input(
        &self,
        authority: &crate::services::platform_manager_contract::NyxAgentExecutionContext,
        model: &str,
        policy: Option<BillingRoutePolicy>,
    ) -> Option<bool> {
        let crate::services::platform_manager_contract::NyxAgentExecutionContext::Owner {
            user_id,
            ..
        } = authority
        else {
            return None;
        };
        if user_id != &self.auth.user_id.to_string() {
            return None;
        }
        live_models(&self.state, &self.auth, policy)
            .await?
            .iter()
            .find(|row| row.id == model)?
            .input_modalities
            .as_ref()
            .map(|modalities| modalities.iter().any(|value| value == "image"))
    }

    async fn preload_skills(
        &self,
        row: &AssistantConversation,
        agent: &crate::models::assistant_agent::AssistantAgent,
    ) -> AppResult<String> {
        super::agent_skills::preload_for_turn(&self.state, row, agent).await
    }

    fn channel_typing(&self, row: &AssistantConversation) -> Option<tokio::task::JoinHandle<()>> {
        super::nyxbot::typing::start(&self.state, row)
    }

    fn checking_notice(&self, row: &AssistantConversation) -> Option<tokio::task::JoinHandle<()>> {
        let origin = crate::services::assistant_checking_notice::destination(row)?;
        let state = self.state.clone();
        let row = row.clone();
        Some(crate::turn_trace::spawn(async move {
            use crate::services::assistant_checking_notice as notice;
            let turn = row.active_turn.as_ref().expect("claimed turn");
            let remaining = (turn.started_at
                + chrono::Duration::from_std(notice::DELAY).expect("bounded notice delay")
                - Utc::now())
            .to_std()
            .unwrap_or_default();
            tokio::time::sleep(remaining).await;
            loop {
                if send_checking_notice(&state, &row, &origin).await {
                    break;
                }
                tokio::time::sleep(notice::POLL_INTERVAL).await;
            }
        }))
    }

    async fn channel_retry_expiry(
        &self,
        row: &AssistantConversation,
        source: &str,
    ) -> AppResult<chrono::DateTime<Utc>> {
        super::nyxbot::late_delivery::retry_expiry(&self.state, row, source).await
    }

    fn admission_acknowledged(
        &self,
        row: &AssistantConversation,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let state = self.state.clone();
        let row = row.clone();
        Some(
            crate::services::shutdown::process()
                .spawn(async move { capacity_notice(&state, &row).await }),
        )
    }

    async fn request(
        &self,
        context: &crate::services::platform_manager_contract::NyxAgentExecutionContext,
        credential: &crate::services::platform_manager_contract::RuntimeCredential,
        request: crate::services::platform_manager_contract::NyxAgentRequest,
    ) -> AppResult<Response> {
        let turn = match context {
            crate::services::platform_manager_contract::NyxAgentExecutionContext::Owner {
                turn,
                ..
            } => &turn.turn_id,
            crate::services::platform_manager_contract::NyxAgentExecutionContext::Public(
                context,
            ) => &context.turn.turn_id,
        };
        crate::turn_trace::response(
            crate::turn_trace::TurnContext::for_turn(turn),
            crate::turn_trace::Stage::Engine,
            async {
                let crate::services::platform_manager_contract::NyxAgentExecutionContext::Owner {
                    user_id,
                    ..
                } = context
                else {
                    return Err(AppError::Forbidden("Owner execution required".into()));
                };
                if user_id != &self.auth.user_id.to_string() {
                    return Err(AppError::Forbidden("Owner execution required".into()));
                }
                let usage = self.turn_usage.as_deref().filter(|id| id.turn_id == *turn);
                let cancel = self.organization
                    && Box::pin(workspace_cancel(
                        &self.state.db,
                        user_id,
                        usage.ok_or(AppError::AssistantTurnRequired)?,
                        &credential.api_key_id,
                        &request,
                    ))
                    .await?;
                let workspace = if self.organization && !cancel {
                    let usage = usage.ok_or(AppError::AssistantTurnRequired)?;
                    let row = engine::get(&self.state.db, user_id, &usage.conversation_id).await?;
                    let access = Box::pin(crate::services::guild::organization::conversation(
                        &self.state.db,
                        &row,
                    ))
                    .await?
                    .ok_or(AppError::AssistantTurnRequired)?;
                    if !access
                        .workspace()
                        .is_some_and(|w| w.payer.bound(&row.id, turn, &credential.api_key_id))
                    {
                        return Err(AppError::AssistantTurnRequired);
                    }
                    Some(super::proxy::WorkspaceEngine {
                        access,
                        key: credential.api_key_id.clone(),
                    })
                } else {
                    None
                };
                box_nyxagent_future(|| {
                    proxy_raw(
                        &self.state,
                        &self.auth,
                        credential.raw_key.as_str(),
                        request.method.as_str(),
                        &request.relative_path,
                        request.body,
                        (!request.idempotency_key.is_empty())
                            .then_some(request.idempotency_key.as_str()),
                        request.destination,
                        request.billing_policy,
                        usage,
                        workspace,
                        self.origin,
                        None,
                    )
                })
                .await
            },
        )
        .await
    }
}

pub async fn turns(
    State(state): State<AppState>,
    auth: AuthUser,
    request: Request<Body>,
) -> AppResult<Response> {
    crate::services::job_health::mongo::scope(turns_inner(state, auth, request)).await
}

async fn turns_inner(
    state: AppState,
    auth: AuthUser,
    request: Request<Body>,
) -> AppResult<Response> {
    let started = Instant::now();
    let user_id = auth.user_id.to_string();
    use crate::services::assistant_model_policy as policies;
    let features = engine::require_enabled_features(&state.db, &user_id).await?;
    let policy_enabled = features.iter().any(|key| key == policies::FLAG);
    let (parts, body) = request.into_parts();
    let bytes =
        super::body_limit::read_body(body, engine::MAX_REQUEST_BYTES, "Assistant turn").await?;
    let input = engine::parse_turn(&bytes)?;
    if !input.attachment_ids.is_empty() || input.retry_of.is_some() {
        super::login_client_context::require_first_party_human(&auth)?;
    }
    if let Some((id, reply)) =
        crate::services::assistant_workspaces::setup::answer::parse(&input.text)
    {
        use crate::services::assistant_workspaces::{Person, setup::answer};
        let person = Person::authenticated(&auth)?;
        let Some(conversation) = input.conversation_id.as_deref().filter(|_| {
            input.attachment_ids.is_empty()
                && input.retry_of.is_none()
                && input.acknowledgement_id.is_none()
        }) else {
            return Err(AppError::BadRequest(
                "Use the original private chat to answer.".into(),
            ));
        };
        let turn = Box::pin(answer::web(&state, person, conversation, id, reply)).await?;
        let frames = [
            json!({"event":"turn.status","cursor":1,"conversation_id":conversation,"turn_id":turn,"status":"running"}),
            json!({"event":"turn.completed","cursor":2,"turn_id":turn,"status":"completed","error":null}),
        ];
        return Ok(sse_response(futures::stream::iter(frames.into_iter().map(
            |event| {
                Ok(Event::default()
                    .event(event["event"].as_str().unwrap_or("error"))
                    .data(event.to_string()))
            },
        ))));
    }
    // Ownership is checked before provisioning or touching a credential.
    let org_access = if let Some(id) = &input.conversation_id {
        engine::get_public_authorized(&state.db, &user_id, id)
            .await?
            .1
    } else {
        None
    };
    // A full set of running replies queues the turn rather than refusing it.
    let permit = state.direct_chat_limiter.admit(&user_id).await?;
    let policy = parts.extensions.get::<BillingRoutePolicy>().copied();
    let mut start = engine::TurnStart::from(&input);
    start.execution_enrollment = auth.execution_enrolled;
    start.org_access = org_access;
    let first_party = super::login_client_context::require_first_party_human(&auth).is_ok();
    let mut context = TurnContext::default();
    if first_party {
        start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
        if let Some(capabilities) = parts
            .headers
            .get("x-nyxid-chat-capabilities")
            .and_then(|value| value.to_str().ok())
        {
            for part in capabilities.split(',').map(str::trim) {
                if part == "nyxbot-handoff-v1" {
                    start.note = Some(engine::HANDOFF_UI_NOTE.into());
                } else if let Some(zone) = part.strip_prefix("timezone=") {
                    context.browser_zone = zone.parse().ok();
                } else if let Some(id) = part.strip_prefix("workspace_id=") {
                    context.workspace_id = Some(id);
                } else if let Some(id) = part.strip_prefix("work_item_id=") {
                    context.work_item_id = Some(id);
                }
            }
        }
        start.title_language = parts
            .headers
            .get("accept-language")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.split(';').next())
            .and_then(crate::services::assistant_title_service::language);
    }
    if start.conversation_id.is_none()
        && start.agent_id.is_none()
        && start.model.is_none()
        && !policy_enabled
    {
        start.model = Some(engine::DEFAULT_MODEL.into());
    }
    if let Some(model) = input.model.as_deref().filter(|m| m.starts_with("nyxid/")) {
        require_available_model(&state, &auth, model).await?;
    }
    let (row, receiver) = policies::with_request_cohort(
        user_id,
        policy_enabled,
        box_nyxagent_future(|| start_turn_inner(&state, auth, &start, policy, permit, context)),
    )
    .await?;
    state
        .jobs
        .assistant
        .turn_admission
        .observe(started.elapsed());
    state
        .jobs
        .mongodb
        .phases
        .turn_admission
        .observe(crate::services::job_health::mongo::Usage::current());
    let mut response = subscribe_events(
        receiver,
        LiveReply::new(state.jobs.assistant.clone()),
        row.active_turn.as_ref().map(|turn| turn.turn_id.clone()),
        started,
    );
    if first_party
        && let Some(id) = row
            .active_turn
            .as_ref()
            .and_then(|turn| turn.turn_id.parse().ok())
    {
        response.headers_mut().insert("x-nyxid-turn-id", id);
    }
    if let Ok(id) = row.id.parse() {
        response.headers_mut().insert("x-nyxid-conversation-id", id);
    }
    Ok(response)
}

/// The billing classification of a server-started turn: the same metered
/// proxy egress as a browser turn on `/assistant/nyxagent/turns`.
pub(crate) const SERVER_TURN_POLICY: BillingRoutePolicy =
    BillingRoutePolicy::Metered(crate::services::billing::route_inventory::BillingIngress::Proxy);

#[path = "assistant_nyxagent_survivor.rs"]
pub(crate) mod survivor;

/// Claim a turn and run it detached. The caller subscribes to the returned
/// receiver before any event is emitted, so even an immediate completion is
/// observable. `auth` is the owner acting (a browser session, or the owner
/// identity NyxID uses for server-started turns).
pub(crate) async fn start_turn(
    state: &AppState,
    auth: AuthUser,
    start: &engine::TurnStart,
    policy: Option<BillingRoutePolicy>,
    permit: DirectChatPermit,
) -> AppResult<(AssistantConversation, broadcast::Receiver<Value>)> {
    Box::pin(start_turn_with_voice(
        state, auth, start, policy, permit, None,
    ))
    .await
}

// Keep large future construction out of the caller's debug poll frame.
#[inline(never)]
fn box_nyxagent_future<F: std::future::Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

pub(crate) async fn start_turn_with_voice(
    state: &AppState,
    auth: AuthUser,
    start: &engine::TurnStart,
    policy: Option<BillingRoutePolicy>,
    permit: DirectChatPermit,
    voice_request_id: Option<&str>,
) -> AppResult<(AssistantConversation, broadcast::Receiver<Value>)> {
    Box::pin(start_turn_with_handoff(
        state,
        auth,
        start,
        policy,
        permit,
        voice_request_id,
        None,
    ))
    .await
}

fn can_track_reply(
    auth: &AuthUser,
    start: &engine::TurnStart,
    voice_request_id: Option<&str>,
) -> bool {
    start.origin == TurnOrigin::User
        && !start.guest
        && voice_request_id.is_none()
        && super::login_client_context::require_first_party_human(auth).is_ok()
}

pub(crate) async fn start_turn_with_handoff(
    state: &AppState,
    auth: AuthUser,
    start: &engine::TurnStart,
    policy: Option<BillingRoutePolicy>,
    permit: DirectChatPermit,
    voice_request_id: Option<&str>,
    handoff: Option<crate::services::machine_desktop_service::handoff::Continuation>,
) -> AppResult<(AssistantConversation, broadcast::Receiver<Value>)> {
    Box::pin(start_turn_inner(
        state,
        auth,
        start,
        policy,
        permit,
        TurnContext {
            voice_request_id,
            handoff,
            ..Default::default()
        },
    ))
    .await
}

#[derive(Default)]
struct TurnContext<'a> {
    workspace_id: Option<&'a str>,
    work_item_id: Option<&'a str>,
    voice_request_id: Option<&'a str>,
    handoff: Option<crate::services::machine_desktop_service::handoff::Continuation>,
    browser_zone: Option<chrono_tz::Tz>,
}

async fn start_turn_inner(
    state: &AppState,
    auth: AuthUser,
    start: &engine::TurnStart,
    policy: Option<BillingRoutePolicy>,
    permit: DirectChatPermit,
    TurnContext {
        workspace_id,
        work_item_id,
        voice_request_id,
        handoff,
        browser_zone,
    }: TurnContext<'_>,
) -> AppResult<(AssistantConversation, broadcast::Receiver<Value>)> {
    let user_id = auth.user_id.to_string();
    let mut admitted = start.clone();
    admitted.capacity = permit.token().cloned();
    use crate::services::security_readiness_service as readiness;
    let team_candidate = matches!(start.origin, TurnOrigin::Orchestrator | TurnOrigin::Group)
        && start.automation_work.is_none()
        && start.automation_parent.is_none();
    let team_ready = readiness::team_restart_enrollment_ready();
    let channel_candidate = start.origin == TurnOrigin::Channel
        && start.owner_instruction_source
            == Some(engine::OwnerInstructionSource::VerifiedPrivateChannel)
        && start.org_access.is_none()
        && !start.guest;
    let channel_ready = channel_candidate && readiness::chat_restart_enrollment_ready();
    if (start.origin == TurnOrigin::Event && readiness::turn_restart_enrollment_ready())
        || (team_candidate && team_ready)
        || channel_ready
    {
        let _ = crate::services::assistant_notification_service::enabled(&state.db, &user_id).await;
    }
    let mut metadata = if start.guild.is_none()
        && engine::restart_enabled(&state.db, &user_id)
        && (!team_candidate || team_ready)
        && voice_request_id.is_none()
        && !start.guest
        && (channel_ready
            || (start.channel.is_none()
                && start.reply_channel.is_none()
                && start.origin != TurnOrigin::Channel))
        && start.invocation_id.is_none()
    {
        Some(box_nyxagent_future(|| restart_metadata(state, &auth, policy)).await)
    } else {
        None
    };
    if let Some(snapshot) = box_nyxagent_future(|| {
        model_policy_snapshot(state, &auth, start, voice_request_id.is_none())
    })
    .await?
    {
        metadata
            .get_or_insert_with(Default::default)
            .policy_snapshot = Some(snapshot);
    }
    let claim = box_nyxagent_future(|| {
        engine::claim_turn_with_handoff(
            &state.db,
            &user_id,
            &admitted,
            &state.encryption_keys,
            voice_request_id,
            metadata,
            handoff,
        )
    })
    .await?;
    let mut row = claim.conversation;
    let credential = claim.credential;
    // Only the authenticated person's admitted web turn can initialize
    // their own setting. A missing or stale hint must never block chat.
    if let Some(zone) = browser_zone
        && can_track_reply(&auth, start, voice_request_id)
        && row.user_id == user_id
        && !row.guest_turn
        && !row.guest_model_setup
        && row.channel.is_none()
        && row.group_id.is_none()
        && row.agent_id.as_deref().is_some_and(|id| row.owns_agent(id))
    {
        let _ = Box::pin(
            crate::services::assistant_settings_service::initialize_timezone(
                &state.db, &user_id, zone, None,
            ),
        )
        .await;
    }
    #[cfg(test)]
    crate::test_utils::pause_committed_admission(&state.db).await;
    let (sender, receiver) = broadcast::channel(256);
    if !crate::services::assistant_turn_restart::owns_subscriber(
        &row,
        &crate::services::assistant_engine_worker::instance().id,
    ) {
        return Ok((row, receiver));
    }
    if let Some(watch) = crate::services::async_service_operation::bound(&state.db, &row).await? {
        crate::services::async_service_operation::apply_delivery(&mut row, &watch);
    }
    if crate::services::guild::requester::report_only(&row) {
        let saved = row
            .active_turn
            .as_ref()
            .and_then(|t| t.events.first())
            .and_then(|e| e.reply_to.first())
            .cloned();
        if row.channel.is_none() {
            row.reply_channel = saved
        }
    }
    let mut text = engine::turn_input(&row, start);
    if start.origin == crate::models::assistant_conversation::TurnOrigin::Channel
        && let Some(prelude) = Box::pin(super::nyxbot::thread_follow::prelude(state, &row)).await
    {
        text.push_str(&prelude);
    }
    credentials::validate_claimed(&state.db, &row, &credential).await?;
    if can_track_reply(&auth, start, voice_request_id)
        && let Some(turn) = &row.active_turn
    {
        crate::services::assistant_stream_replay::REPLAY.retain_stream(
            crate::services::assistant_stream_replay::Key {
                owner: user_id,
                conversation: row.id.clone(),
                turn: turn.turn_id.clone(),
            },
            sender.subscribe(),
        );
    }
    let selection =
        workspace_id.and_then(|id| panel::Selection::new(&auth, &row, id, work_item_id));
    let driver = box_turn_driver(
        state.clone(),
        auth,
        row.clone(),
        text,
        credential,
        policy,
        permit,
        Events {
            inflight: None,
            checkpoint: None,
            sender,
            cursor: 0,
            reset_notified: false,
        },
    );
    if let Some(selection) = selection {
        state
            .shutdown
            .spawn(panel::CURRENT.scope(selection, driver));
    } else {
        state.shutdown.spawn(driver);
    }
    Ok((row, receiver))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn box_turn_driver(
    state: AppState,
    auth: AuthUser,
    row: AssistantConversation,
    text: String,
    credential: AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    permit: DirectChatPermit,
    events: Events,
) -> futures::future::BoxFuture<'static, ()> {
    Box::pin(run_turn(state, auth, row, text, credential, policy, permit, events).in_current_span())
}

pub(super) async fn model_policy_snapshot(
    state: &AppState,
    auth: &AuthUser,
    start: &engine::TurnStart,
    permit_platform: bool,
) -> AppResult<Option<crate::services::assistant_model_policy::AdmissionSnapshot>> {
    use crate::services::{assistant_model_policy as policy, assistant_team_service as team};
    let actor = auth.user_id.to_string();
    if !policy::active_for_turn(&state.db, &actor, start).await? {
        return Ok(None);
    }
    let agent = if start.origin == TurnOrigin::Group
        && let Some(access) = start.org_access.as_ref()
        && access.shared().is_none()
        && let Some(id) = &start.conversation_id
    {
        let row = access.conversation(&state.db, &actor, id).await?;
        if row.collaboration.is_some() {
            return Err(crate::services::org_group_service::missing());
        }
        let agent_id = row
            .agent_id
            .as_deref()
            .ok_or_else(crate::services::org_group_service::missing)?;
        access.agent(&state.db, &actor, agent_id).await?
    } else if let Some(id) = &start.conversation_id {
        let row = engine::get(&state.db, &actor, id).await?;
        team::agent_for_conversation(&state.db, &row).await?
    } else if let Some(id) = &start.agent_id {
        team::agent(&state.db, &actor, id).await?
    } else {
        team::ensure_nyxbot(&state.db, &actor).await?
    };
    let policies = policy::for_agent(&state.db, &actor, &agent.user_id).await?;
    let targets = policy::targets(&policies);
    let mut unavailable_profiles = std::collections::HashSet::new();
    if targets.iter().any(|id| id.starts_with("nyxagent/")) {
        let models = live_models(state, auth, Some(SERVER_TURN_POLICY))
            .await
            .unwrap_or_default();
        unavailable_profiles.extend(
            targets
                .iter()
                .copied()
                .filter(|id| {
                    id.starts_with("nyxagent/")
                        && !models.iter().any(|m| m.id == *id && m.available)
                })
                .map(str::to_owned),
        );
    }
    let platform_rate_ttl = if permit_platform
        && !start.guest
        && targets.iter().any(|id| id.starts_with("nyxid/"))
        && crate::services::feature_flag_service::personal_flag_enabled(
            &state.db,
            &actor,
            crate::services::platform_model_service::FLAG,
        )
        .await?
        && platform_bridge_ready(state, auth).await
    {
        Some(state.config.billing_rate_cache_ttl_secs)
    } else {
        None
    };
    Ok(Some(policy::AdmissionSnapshot {
        actor,
        agent_id: agent.id,
        policies,
        unavailable_profiles,
        platform_rate_ttl,
    }))
}

async fn discover_deployment(
    state: &AppState,
    auth: &AuthUser,
    policy: Option<BillingRoutePolicy>,
    lookup: crate::services::assistant_nyxagent_runtime::CapabilityLookup,
    slot: &mut Option<AssistantCredential>,
) -> Option<crate::models::assistant_conversation::ReattachDeployment> {
    use crate::services::assistant_nyxagent_runtime as runtime;
    let (destination, value) = runtime::fetch_capabilities(
        state,
        lookup,
        &auth.user_id.to_string(),
        |destination| async move {
            let credential = match slot {
                Some(credential) => credential,
                None => slot.insert(metadata_credential(state, auth).await?),
            };
            box_nyxagent_future(|| {
                proxy_raw(
                    state,
                    auth,
                    credential.raw_key.as_str(),
                    "GET",
                    "v1/capabilities",
                    None,
                    None,
                    Some(destination),
                    policy,
                    None,
                    None,
                    TurnOrigin::User,
                    matches!(lookup, runtime::CapabilityLookup::Warmup)
                        .then_some(super::proxy::CapabilityWarmup),
                )
            })
            .await
        },
    )
    .await?;
    runtime::reattach_deployment(destination, &value)
}

pub(super) async fn restart_metadata(
    state: &AppState,
    auth: &AuthUser,
    policy: Option<BillingRoutePolicy>,
) -> engine::RestartMetadata {
    use crate::services::assistant_nyxagent_runtime as runtime;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut credential = None;
    let deployment = tokio::time::timeout_at(
        deadline,
        discover_deployment(
            state,
            auth,
            policy,
            runtime::CapabilityLookup::Admission,
            &mut credential,
        ),
    )
    .await
    .ok()
    .flatten();
    let models = if deployment.is_some() {
        tokio::time::timeout_at(
            deadline,
            box_nyxagent_future(|| live_model_info(state, auth, policy, &mut credential)),
        )
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    engine::RestartMetadata {
        deployment,
        models,
        policy_snapshot: None,
    }
}

#[cfg(test)]
pub(crate) fn subscribe_events_for_test(receiver: broadcast::Receiver<Value>) -> Response {
    subscribe_events(
        receiver,
        LiveReply::new(Default::default()),
        None,
        Instant::now(),
    )
}

#[derive(Deserialize)]
pub struct ResumeQuery {
    after_cursor: u64,
}

pub async fn resume_events(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((conversation, turn)): Path<(String, String)>,
    Query(query): Query<ResumeQuery>,
) -> AppResult<Response> {
    use crate::services::{
        assistant_engine_worker, assistant_stream_replay, assistant_turn_restart,
    };
    use axum::http::StatusCode;
    use futures::StreamExt;

    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled_features(&state.db, &owner).await?;
    let row = engine::get_public(&state.db, &owner, &conversation).await?;
    if !row.active_turn.as_ref().is_some_and(|active| {
        active.turn_id == turn && !active.stop_requested && active.origin == TurnOrigin::User
    }) {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if !assistant_turn_restart::owns_subscriber(&row, &assistant_engine_worker::instance().id) {
        return Ok(StatusCode::CONFLICT.into_response());
    }
    let key = assistant_stream_replay::Key {
        owner,
        conversation,
        turn,
    };
    let events = match assistant_stream_replay::REPLAY.subscribe(&key, query.after_cursor) {
        Ok(events) => events,
        Err(assistant_stream_replay::SubscribeError::Unavailable) => {
            return Ok(StatusCode::CONFLICT.into_response());
        }
        Err(assistant_stream_replay::SubscribeError::OwnerLimit) => {
            let mut response = StatusCode::TOO_MANY_REQUESTS.into_response();
            response
                .headers_mut()
                .insert("retry-after", "5".parse().unwrap());
            return Ok(response);
        }
    };
    Ok(sse_response(events.map(|frame| {
        Ok(Event::default().event(&frame.name).data(&frame.data))
    })))
}

fn subscribe_events(
    mut receiver: broadcast::Receiver<Value>,
    mut timing: LiveReply,
    turn: Option<String>,
    started: Instant,
) -> Response {
    let stream = async_stream::stream! {
        loop {
            let event = match receiver.recv().await {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let elapsed = started.elapsed();
            if timing.event(&event, elapsed) && let Some(turn) = &turn {
                crate::turn_trace::milestone(turn, crate::turn_trace::Stage::FirstText, Some(elapsed.as_millis() as u64), None);
            }
            let terminal = event["event"] == "turn.completed";
            yield Ok::<_, Infallible>(
                Event::default()
                    .event(event["event"].as_str().unwrap_or("error"))
                    .data(event.to_string()),
            );
            if terminal {
                break;
            }
        }
    };
    sse_response(stream)
}

fn sse_response(
    stream: impl futures::Stream<Item = Result<Event, Infallible>> + Send + 'static,
) -> Response {
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    response
        .headers_mut()
        .insert("cache-control", "no-cache, no-transform".parse().unwrap());
    response
}

/// How long one live stream stays open before the browser reconnects (and
/// is authenticated again).
const LIVE_STREAM_SECS: u64 = 280;

/// `GET /assistant/nyxagent/live`: the owner's assistant changes as they
/// happen, so the browser refreshes a thread, the agents or a group the
/// moment NyxID changes it instead of polling. Frames carry identifiers
/// only, each also naming its `type`: `ready`, `conversation` `{id,
/// group_id, turn_id, messages}`, `group` `{id}`, `channels`, and `resync`
/// when changes may have been missed. 503 while this replica's change stream
/// is not delivering, 429 past the per-owner stream cap: the browser keeps
/// polling and retries.
pub async fn live(State(state): State<AppState>, auth: AuthUser) -> AppResult<Response> {
    use crate::services::assistant_live::LiveEvent;
    let user_id = auth.user_id.to_string();
    let features = engine::require_enabled_features(&state.db, &user_id).await?;
    let workspace_updates = crate::services::assistant_workspaces::setup::cards_enabled(&features)
        && super::login_client_context::require_first_party_human(&auth).is_ok();
    // Promise live updates only while this replica's change stream delivers;
    // otherwise the browser keeps polling and retries shortly.
    let mut open = state.assistant_live.watch_open();
    if !*open.borrow_and_update() {
        let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
        response
            .headers_mut()
            .insert("retry-after", "5".parse().unwrap());
        return Ok(response);
    }
    let Some(mut subscription) = state.assistant_live.subscribe_owner(&user_id) else {
        let mut response = StatusCode::TOO_MANY_REQUESTS.into_response();
        response
            .headers_mut()
            .insert("retry-after", "30".parse().unwrap());
        return Ok(response);
    };
    let lifetime = Duration::from_secs(LIVE_STREAM_SECS);
    #[cfg(test)]
    let lifetime = state.assistant_live.stream_lifetime.unwrap_or(lifetime);
    let deadline = tokio::time::Instant::now() + lifetime;
    let stream = async_stream::stream! {
        yield Ok::<_, Infallible>(
            Event::default().event("ready").data(if workspace_updates {
                json!({"type":"ready","workspace_cursor":subscription.workspace_cursor}).to_string()
            } else {
                json!({"type":"ready"}).to_string()
            }),
        );
        loop {
            let event = tokio::select! {
                event = subscription.events.recv() => event,
                // The change stream dropped: end, so the browser polls again.
                _ = open.wait_for(|open| !*open) => break,
            };
            let (name, data) = match event {
                Ok(LiveEvent::Conversation { id, user_id: owner, group_id, turn_id, messages, title_changed })
                    if owner == user_id =>
                {
                    ("conversation", json!({"type": "conversation", "id": id,
                        "group_id": group_id, "turn_id": turn_id, "messages": messages, "title_changed": title_changed}))
                }
                Ok(LiveEvent::Workspace { id, user_id: owner, cursor }) if workspace_updates && owner == user_id => {
                    ("workspace", json!({"type":"workspace","id":id,"workspace_cursor":cursor}))
                }
                Ok(LiveEvent::OrgGroup { id, user_id: owner }) if owner == user_id => {
                    // The channel routes candidates; authority is live again at delivery,
                    // including the first delivery after subscribing.
                    let eligible=if crate::services::collaboration_group_service::marked(&state.db,&id).await.unwrap_or(false) {
                        crate::services::collaboration_group_service::get(&state.db,&user_id,&id).await.is_ok()
                    } else {crate::services::org_group_service::get(&state.db,&user_id,&id,None).await.is_ok()};
                    if !eligible {continue;}
                    ("group", json!({"type":"group","id":id}))
                }
                Ok(LiveEvent::Group { id, user_id: owner }) if owner == user_id => {
                    ("group", json!({"type": "group", "id": id}))
                }
                Ok(LiveEvent::ChannelThread { id, user_id:owner, channel_id, parent_id, conversation_id }) if owner==user_id => {
                    ("channel_thread",json!({"type":"channel_thread","id":id,"channel_id":channel_id,"parent_id":parent_id,"conversation_id":conversation_id}))
                }
                Ok(LiveEvent::ChannelBot { user_id: owner, .. }) if owner == user_id => {
                    ("channels", json!({"type": "channels"}))
                }
                Ok(LiveEvent::Settings { user_id: owner }) if owner == user_id => {
                    ("settings", json!({"type":"settings"}))
                }
                Ok(LiveEvent::Notification { id, user_id: owner }) if owner == user_id => {
                    ("notification", json!({"type": "notification", "id": id}))
                }
                Ok(LiveEvent::Approvals { user_id: owner }) if owner == user_id => {
                    ("approvals", json!({"type": "approvals"}))
                }
                Ok(LiveEvent::Resync) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    ("resync", json!({"type": "resync"}))
                }
                Err(broadcast::error::RecvError::Closed) => break,
                Ok(_) => continue,
            };
            yield Ok(Event::default().event(name).data(data.to_string()));
        }
    };
    // Expiry must also end the body while a group's access check is pending.
    let mut response = sse_response(stream.take_until(tokio::time::sleep_until(deadline)));
    response
        .extensions_mut()
        .insert(crate::services::shutdown::RecoverableSubscription);
    Ok(response)
}

fn manager_egress(
    state: &AppState,
) -> std::sync::Arc<dyn crate::services::platform_manager_contract::NyxAgentEgress> {
    crate::services::assistant_nyxagent_egress::producer(
        state.clone(),
        crate::services::platform_personal_binding_service::producer(state.clone()),
        super::agent_skills::preload_context(state.clone()),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_turn(
    state: AppState,
    auth: AuthUser,
    row: AssistantConversation,
    text: String,
    credential: AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    permit: DirectChatPermit,
    events: Events,
) {
    let egress = if row
        .active_turn
        .as_ref()
        .is_some_and(|turn| turn.platform_origin.is_some())
    {
        manager_egress(&state)
    } else {
        turn_http_egress(&row, state.clone(), auth.clone())
    };
    let settled = box_nyxagent_future(|| {
        crate::services::assistant_nyxagent_runtime::run_owner_turn(
            state.clone(),
            egress,
            row.clone(),
            text,
            credential,
            policy,
            permit,
            events,
        )
    })
    .await;
    if let Some(settled) = settled {
        tracing::debug!(conversation_id = %row.id, message_id = %settled.message_id, "Assistant reply settled");
        if settled.error.is_none()
            && row.message_count == 1
            && crate::services::assistant_title_service::eligible(&row)
        {
            super::assistant_titles::spawn(state.clone(), auth, row.id.clone());
        }
        if let Some(turn) = row.active_turn.as_ref() {
            let reply = crate::services::platform_manager_contract::ReplyRef {
                turn: crate::services::platform_manager_contract::TurnRef {
                    conversation_id: row.id.clone(),
                    turn_id: turn.turn_id.clone(),
                },
                reply_id: settled.message_id.clone(),
            };
            if let Err(error) = crate::services::platform_manager_delivery::saved_personal_reply(
                &state, &row, &reply,
            )
            .await
            {
                tracing::warn!(
                    error_code = error.error_code(),
                    "Saved manager event reply delivery deferred or refused"
                );
            }
        }
        super::assistant_team::after_turn_boxed(state, row, settled.text, settled.error).await;
    }
}

#[cfg(test)]
#[path = "assistant_nyxagent_tests.rs"]
mod tests;

#[path = "assistant_nyxagent_steering.rs"]
pub(super) mod steering;
pub use steering::{capabilities, steer};

#[cfg(test)]
use crate::services::assistant_nyxagent_runtime::images;

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn execute_turn(
    state: &AppState,
    auth: &AuthUser,
    row: &AssistantConversation,
    text: &str,
    credential: &mut AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    events: &mut Events,
    block_id: &str,
    partial: &mut String,
    instruction_context: &mut Option<crate::services::assistant_instruction_context::Prepared>,
) -> Result<engine::TurnResult, TurnError> {
    let egress = turn_http_egress(row, state.clone(), auth.clone());
    let context = crate::services::assistant_nyxagent_runtime::owner_context(row)
        .map_err(|_| TurnError::new("assistant_unavailable"))?;
    crate::services::assistant_nyxagent_runtime::execute_owner_turn(
        state,
        egress.as_ref(),
        &context,
        row,
        text,
        credential,
        policy,
        events,
        block_id,
        partial,
        instruction_context,
        None,
    )
    .await
}

pub(crate) async fn send_checking_notice(
    state: &AppState,
    row: &AssistantConversation,
    origin: &crate::models::assistant_conversation::ChannelOrigin,
) -> bool {
    use crate::services::assistant_checking_notice as notice;
    if !notice::claim(&state.db, row, Utc::now())
        .await
        .unwrap_or(false)
    {
        return false;
    }
    super::nyxbot::deliver_to_for(
        state,
        row,
        origin,
        notice::TEXT,
        None,
        super::nyxbot::supplemental::Purpose::CheckingNotice,
    )
    .await;
    true
}

pub(crate) async fn capacity_notice(state: &AppState, row: &AssistantConversation) {
    use engine::PrimaryDestination;
    let turn = row.active_turn.as_ref().expect("claimed turn");
    let destination = engine::answer_routing(row, turn).primary;
    if turn.origin == crate::models::assistant_conversation::TurnOrigin::Trigger
        || turn.trigger_run_id.is_some()
        || !matches!(
            destination,
            PrimaryDestination::ChannelEvent { .. } | PrimaryDestination::ChatUpdate { .. }
        )
    {
        return;
    }
    if !crate::services::assistant_turn_observability::claim_notice(&state.db, row, Utc::now())
        .await
        .unwrap_or(false)
    {
        return;
    }
    let text = crate::services::assistant_turn_observability::CAPACITY_ACKNOWLEDGEMENT;
    match destination {
        PrimaryDestination::ChannelEvent { origin } => {
            super::nyxbot::deliver_to_for(
                state,
                row,
                &origin,
                text,
                None,
                super::nyxbot::supplemental::Purpose::CapacityNotice,
            )
            .await
        }
        PrimaryDestination::ChatUpdate { origins } => {
            // One notice per turn, to the primary chat only.
            if let Some(origin) = origins.first() {
                super::nyxbot::deliver_to_for(
                    state,
                    row,
                    origin,
                    text,
                    None,
                    super::nyxbot::supplemental::Purpose::CapacityNotice,
                )
                .await;
            }
        }
        _ => {}
    }
}

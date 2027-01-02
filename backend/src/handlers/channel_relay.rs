//! Agent-facing channel relay endpoints (API-key or reply-token authenticated).
//!
//! These endpoints allow agents to send asynchronous replies to platform
//! conversations, edit previously-sent platform replies, list conversation
//! message history, and resolve platform senders to NyxID users.
//!
//! Reply tokens are single-use for the initial `POST /reply` send: their JTI is
//! consumed on first successful use. `POST /reply/update` reuses the same token
//! by validating signature + bindings and requiring that the JTI was already
//! consumed by the original send, which ties edits to a prior reply without
//! minting a separate edit-only token.

use crate::services::channel_thread_service::gateway::{ReplyError, ReplyFailure, ReplyResult};
use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Path, Query, Request, State},
    http::HeaderMap,
};
use base64::Engine as _;
use chrono::Utc;
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::crypto::jwt;
use crate::errors::{AppError, AppResult};
use crate::handlers::channel_bots::{hash_conversation_id, resolve_adapter};
use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};
use crate::models::channel_bot::ChannelBot;
use crate::models::channel_conversation::{COLLECTION_NAME as CONVERSATIONS, ChannelConversation};
use crate::models::channel_message::ChannelMessage;
use crate::models::notification_channel::{
    COLLECTION_NAME as NOTIFICATION_CHANNELS, NotificationChannel,
};
use crate::models::reply_token_use::{COLLECTION_NAME as REPLY_TOKEN_USES, ReplyTokenUse};
use crate::mw::auth::{AuthMethod, AuthUser, OptionalAuthUser};
use crate::services::channel_guest_access::relay as guest_relay;
use crate::services::{
    audit_service, channel_bot_service, channel_media_service,
    channel_platform::{OutboundEdit, OutboundReply},
    channel_relay_service, channel_reply_plan,
    channel_send_service::{self, is_concrete_platform_address},
    org_service,
};
use crate::telemetry::{
    TelemetryContext, TelemetryEvent, emit_event, hash_short_id, should_sample_event,
};

// ---------------------------------------------------------------------------
// Request types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AsyncReplyRequest {
    /// Explicitly request the original admitted thread; absent preserves legacy sends.
    #[serde(default)]
    pub thread_reply: bool,
    pub message_id: String,
    pub reply: AsyncReplyBody,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateReplyRequest {
    /// Upstream platform message ID. Telegram numbers messages per chat, so
    /// this alone does not identify one outbound row.
    pub message_id: String,
    /// NyxID `message_id` returned by `/reply` or `/send`; pins the edit to
    /// that exact outbound row.
    #[serde(default)]
    pub outbound_message_id: Option<String>,
    pub reply: AsyncReplyBody,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct AsyncReplyBody {
    pub text: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub attachments: Vec<crate::services::channel_platform::OutboundAttachment>,
}

impl std::fmt::Debug for AsyncReplyBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsyncReplyBody")
            .field("content", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendMessageRequest {
    pub conversation_id: String,
    pub message: AsyncReplyBody,
    pub idempotency_key: Option<String>,
}

impl std::fmt::Debug for SendMessageRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendMessageRequest")
            .field("conversation_id", &self.conversation_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AgentConversationItem {
    pub id: String,
    pub platform: String,
    pub platform_conversation_type: String,
    pub addressable: bool,
    pub allow_agent_initiated: bool,
    pub capabilities: crate::services::channel_platform::ChannelCapabilities,
    #[schema(required)]
    pub last_message_at: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AgentConversationListResponse {
    pub conversations: Vec<AgentConversationItem>,
    pub total: u64,
    pub page: u64,
    pub per_page: u64,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListMessagesQuery {
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_per_page")]
    pub per_page: u64,
}

fn default_page() -> u64 {
    1
}

fn default_per_page() -> u64 {
    50
}

#[derive(Debug, Deserialize)]
pub struct ResolveSenderQuery {
    pub platform: String,
    pub platform_id: String,
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AsyncReplyResponse {
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Platform acceptance receipt; does not prove that a recipient saw the message.
    #[schema(nullable = false)]
    pub platform_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub delivered_as: Option<Vec<String>>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UpdateReplyResponse {
    pub upstream_message_id: String,
    pub edited_at: String,
}

/// Metadata-only message summary returned from
/// `GET /api/v1/channel-relay/messages/{conversation_id}`.
///
/// **Breaking change (ADR-013):** this response used to include `text` and
/// `attachments`. Per the NyxID pure-passthrough principle, message content
/// is no longer stored or returned. Agents that need historical bodies must
/// keep their own conversation state.
#[derive(Debug, Serialize)]
pub struct MessageItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_completeness: Option<crate::models::channel_message::TextCompleteness>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryItem>,
    pub attachments: Vec<MessageAttachmentItem>,
    pub id: String,
    pub direction: String,
    pub platform: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_platform_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_display_name: Option<String>,
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_status: Option<String>,
    pub callback_failure_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    pub created_at: String,
}

/// Metadata-only projection of an authorized WhatsApp outbound record.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeliveryItem {
    pub status: &'static str,
    pub complete: bool,
    #[schema(required)]
    pub expected_components: Option<u32>,
    pub recipient_only: bool,
    #[schema(required)]
    pub failure_code: Option<u32>,
    pub components: Vec<DeliveryComponentItem>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeliveryComponentItem {
    pub platform_message_id: String,
    pub status: &'static str,
    #[schema(required)]
    pub sent_at: Option<String>,
    #[schema(required)]
    pub delivered_at: Option<String>,
    #[schema(required)]
    pub read_at: Option<String>,
    #[schema(required)]
    pub played_at: Option<String>,
    #[schema(required)]
    pub failed_at: Option<String>,
    pub error_codes: Vec<i64>,
}

impl From<crate::services::channel_delivery_service::DeliverySummary> for DeliveryItem {
    fn from(summary: crate::services::channel_delivery_service::DeliverySummary) -> Self {
        Self {
            status: summary.status,
            complete: summary.complete,
            expected_components: summary.expected_components,
            recipient_only: summary.recipient_only,
            failure_code: summary.failure_code,
            components: summary
                .components
                .into_iter()
                .map(|part| DeliveryComponentItem {
                    platform_message_id: part.id,
                    status: part.status,
                    sent_at: part.times.sent_at.map(|time| time.to_rfc3339()),
                    delivered_at: part.times.delivered_at.map(|time| time.to_rfc3339()),
                    read_at: part.times.read_at.map(|time| time.to_rfc3339()),
                    played_at: part.times.played_at.map(|time| time.to_rfc3339()),
                    failed_at: part.times.failed_at.map(|time| time.to_rfc3339()),
                    error_codes: part.error_codes,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MessageAttachmentItem {
    pub content_type: String,
    pub url: String,
    pub download_url: String,
    pub platform_message_id: Option<String>,
    pub file_key: Option<String>,
    pub image_key: Option<String>,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct MessageListResponse {
    pub messages: Vec<MessageItem>,
    pub total: u64,
    pub page: u64,
    pub per_page: u64,
}

#[derive(Debug, Serialize)]
pub struct ResolveSenderResponse {
    pub platform: String,
    pub platform_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nyxid_user_id: Option<String>,
    pub linked: bool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Platforms that support `metadata.card` as a content carrier.
///
/// Feishu Card JSON 2.0 is the only card format currently wired through the
/// proxy. Telegram and Discord have their own rich-message concepts
/// (inline keyboards, embeds) but route through different metadata keys,
/// so a `card` key sent to them would drop on the floor and the reply
/// would go out as empty text.
fn validate_reply_for_adapter(
    body: &AsyncReplyBody,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<()> {
    validate_reply_parts(
        body.text.as_deref(),
        body.metadata.as_ref(),
        body.attachments
            .iter()
            .map(|attachment| (attachment.kind, attachment.mime_type.as_deref())),
        adapter,
    )
}

fn validate_prepared_reply(
    body: &OutboundReply,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<()> {
    validate_reply_parts(
        body.text.as_deref(),
        body.metadata.as_ref(),
        body.attachments
            .iter()
            .map(|attachment| (attachment.kind, attachment.mime_type.as_deref())),
        adapter,
    )
}

// Platform validation checks shape and MIME first. Target restrictions are
// applied separately so replies retain their credential and error ordering.
fn validate_target_media(
    body: &AsyncReplyBody,
    prepared: Option<&OutboundReply>,
    capabilities: &crate::services::channel_platform::ChannelCapabilities,
) -> AppResult<()> {
    let supported = capabilities.media.outbound;
    let unsupported = match prepared {
        Some(reply) => reply
            .attachments
            .iter()
            .any(|a| !supported.contains(&a.kind)),
        None => body
            .attachments
            .iter()
            .any(|a| !supported.contains(&a.kind)),
    };
    if unsupported {
        return Err(AppError::ChannelMediaUnsupported);
    }
    Ok(())
}

fn validate_reply_parts<'a>(
    text: Option<&str>,
    metadata: Option<&serde_json::Value>,
    attachments: impl ExactSizeIterator<
        Item = (
            crate::services::channel_platform::MediaKind,
            Option<&'a str>,
        ),
    >,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<()> {
    if channel_reply_plan::commonmark(metadata)
        && !channel_reply_plan::supports_commonmark(adapter.platform_id())
    {
        return Err(AppError::ValidationError(
            "CommonMark relay formatting is supported for Telegram, Lark, Feishu and Discord"
                .into(),
        ));
    }
    let count = attachments.len();
    if count > 10 {
        return Err(AppError::ValidationError(
            "At most 10 attachments are allowed".into(),
        ));
    }
    let supported = adapter.media_capabilities().outbound;
    for (kind, mime_type) in attachments {
        if !supported.contains(&kind) {
            return Err(AppError::ValidationError(format!(
                "Unsupported media kind {}; supported kinds: {}",
                kind.as_str(),
                supported
                    .iter()
                    .map(|kind| kind.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if mime_type.is_some_and(|mime| {
            reqwest::multipart::Part::bytes(Vec::new())
                .mime_str(mime)
                .is_err()
        }) {
            return Err(AppError::ValidationError(
                "Invalid attachment MIME type".into(),
            ));
        }
    }
    if count > 0
        || text.is_some_and(|text| !text.is_empty())
        || metadata.is_some_and(|metadata| adapter.supports_reply_metadata(metadata))
    {
        return Ok(());
    }
    if metadata.and_then(|metadata| metadata.get("card")).is_some() {
        return Err(AppError::ValidationError(format!(
            "metadata.card is only supported on Lark/Feishu (got platform={})",
            adapter.platform_id()
        )));
    }
    Err(AppError::ValidationError(
        "Reply must include non-empty text or metadata.card".to_string(),
    ))
}

/// Returns true if a reply to `(original_message, conversation)` must be
/// rejected because it targets a device channel (NyxID#221 / ADR-013).
///
/// Both fields are independently load-bearing:
///
/// * `conversation_platform == "device"` covers the happy path where the
///   conversation row itself is a device channel.
/// * `original_platform == "device"` covers **legacy `ChannelMessage` rows**
///   written by the prior event-gateway behavior — when device events
///   were stored with `platform="device"` on the message row while the
///   parent conversation was still Telegram/Discord/Lark/Feishu. Those
///   rows survived the upgrade and must not dispatch through a bot
///   adapter. The new `forward_event` filter (see
///   `channel_event_service::conversation_lookup_filter`) prevents new
///   such rows from being created, but pre-existing ones can only be
///   blocked here.
fn is_device_reply_forbidden(original_platform: &str, conversation_platform: &str) -> bool {
    original_platform == "device" || conversation_platform == "device"
}

pub(crate) fn message_to_item(
    msg: &crate::models::channel_message::ChannelMessage,
    base_url: &str,
) -> MessageItem {
    MessageItem {
        text_completeness: msg.text_completeness,
        delivery: None,
        attachments: msg
            .attachments
            .iter()
            .enumerate()
            .map(|(index, a)| MessageAttachmentItem {
                content_type: a.content_type.clone(),
                url: a.provider_ref.clone(),
                download_url: channel_media_service::download_url(base_url, &msg.id, index),
                platform_message_id: a.platform_message_id.clone(),
                file_key: a.file_key.clone(),
                image_key: a.image_key.clone(),
                filename: a.filename.clone(),
                mime_type: a.mime_type.clone(),
                size_bytes: a.size_bytes,
            })
            .collect(),
        id: msg.id.clone(),
        direction: msg.direction.clone(),
        platform: msg.platform.clone(),
        platform_message_id: msg.platform_message_id.clone(),
        sender_platform_id: msg.sender_platform_id.clone(),
        sender_display_name: msg.sender_display_name.clone(),
        content_type: msg.content_type.clone(),
        callback_failure_reason: msg.callback_failure_reason.clone(),
        callback_status: msg.callback_status.clone(),
        reply_to_message_id: msg.reply_to_message_id.clone(),
        created_at: msg.created_at.to_rfc3339(),
    }
}

/// Padding applied to `ReplyTokenUse.exp_at` on insert so the TTL index does
/// not GC a usage record while the validator would still accept the same
/// token. Covers the validator's `RELAY_REPLY_CLOCK_SKEW_SECS` acceptance
/// window past `exp` plus MongoDB's ~60s TTL-monitor sweep interval.
const REPLY_TOKEN_USE_TTL_BUFFER_SECS: i64 = 120;

#[derive(Debug)]
pub(crate) struct ReplyRequestContext {
    original: ChannelMessage,
    conversation: ChannelConversation,
    attributed_api_key_id: String,
    validated_bot: Option<ChannelBot>,
    reply_claims: Option<ValidatedReplyClaims>,
}

struct ValidatedReplyClaims(Box<jwt::RelayReplyClaims>);

impl std::fmt::Debug for ValidatedReplyClaims {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ValidatedReplyClaims([redacted])")
    }
}

#[derive(Debug)]
struct ReplyContextError {
    error: AppError,
    class: ReplyFailure,
    reply_claims: Option<ValidatedReplyClaims>,
}

impl From<ReplyError> for ReplyContextError {
    fn from(failure: ReplyError) -> Self {
        Self {
            error: failure.error,
            class: failure.class,
            reply_claims: None,
        }
    }
}

impl From<AppError> for ReplyContextError {
    fn from(error: AppError) -> Self {
        ReplyError::from(error).into()
    }
}

pub(crate) fn image_reply_audience(
    context: &ReplyRequestContext,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<String> {
    let original = &context.original;
    let bot_id = context
        .validated_bot
        .as_ref()
        .map(|bot| bot.id.as_str())
        .or(original.channel_bot_id.as_deref())
        .ok_or_else(|| AppError::NotFound("Image bot unavailable".into()))?;
    let mut reply = OutboundReply {
        text: None,
        metadata: None,
        attachments: Vec::new(),
        reply_to_platform_message_id: original.platform_message_id.clone(),
    };
    adapter.reply_context(
        crate::services::channel_image_audience::message_thread(original),
        original.created_at,
        &mut reply.metadata,
    );
    Ok(crate::services::channel_image_audience::resolve(
        bot_id,
        adapter.platform_id(),
        original
            .platform_conversation_id
            .as_deref()
            .unwrap_or(&context.conversation.platform_conversation_id),
        &reply,
    ))
}

#[derive(Debug)]
struct EditRequestContext {
    outbound: ChannelMessage,
    conversation: ChannelConversation,
    bot: ChannelBot,
    attributed_api_key_id: String,
    /// The caller named the exact row, or a reply token's inbound anchor
    /// bounds it to one chat.
    row_pinned: bool,
}

fn extract_bearer_token(headers: &HeaderMap) -> AppResult<Option<String>> {
    let Some(raw) = headers.get("authorization") else {
        return Ok(None);
    };

    let auth = raw
        .to_str()
        .map_err(|_| AppError::Unauthorized("Invalid authorization header".to_string()))?;
    Ok(auth
        .strip_prefix("Bearer ")
        .map(std::string::ToString::to_string))
}

/// Peek at the (unverified) JWT payload to decide which auth branch this
/// request belongs to. Signature verification is intentionally deferred to
/// `validate_relay_reply_token` — a forged `aud` here only routes the
/// request into the reply-token pipeline, which then fails signature.
fn token_targets_reply_audience(token: &str) -> bool {
    let parts: Vec<&str> = token.splitn(3, '.').collect();
    if parts.len() < 2 {
        return false;
    }

    let payload = match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[1]) {
        Ok(bytes) => bytes,
        Err(_) => match base64::engine::general_purpose::URL_SAFE.decode(parts[1]) {
            Ok(bytes) => bytes,
            Err(_) => return false,
        },
    };

    let Ok(claims) = serde_json::from_slice::<serde_json::Value>(&payload) else {
        return false;
    };

    let reply_audience = |aud: &str| {
        matches!(
            aud,
            jwt::RELAY_REPLY_AUDIENCE | jwt::GUEST_RELAY_REPLY_AUDIENCE
        )
    };
    match claims.get("aud") {
        Some(serde_json::Value::String(aud)) => reply_audience(aud),
        Some(serde_json::Value::Array(auds)) => auds
            .iter()
            .any(|aud| aud.as_str().is_some_and(reply_audience)),
        _ => false,
    }
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GuestToolsRequest {
    List,
    Call {
        request_id: uuid::Uuid,
        tool_name: String,
        arguments: serde_json::Value,
    },
}

struct GuestToolCall {
    db: mongodb::Database,
    source: ChannelMessage,
    route: ChannelConversation,
    bot: ChannelBot,
    expires_at: i64,
    request_id: String,
    tool_name: String,
    arguments: serde_json::Value,
}

fn execute_guest_tool<'a>(
    session: &'a mut mongodb::ClientSession,
    call: &'a GuestToolCall,
) -> futures::future::BoxFuture<'a, AppResult<serde_json::Value>> {
    use crate::services::channel_guest_access::{guest_tools, policy};
    Box::pin(async move {
        if call.expires_at <= Utc::now().timestamp() {
            return Err(AppError::TokenExpired);
        }
        let turn = call
            .source
            .guest_relay
            .as_ref()
            .ok_or_else(policy::denied)?;
        guest_relay::fence_data_in_session(
            &call.db,
            session,
            &call.source,
            &call.route,
            &call.bot,
            &call.request_id,
        )
        .await?;
        guest_tools::execute_records_in_session(
            &call.db,
            session,
            turn,
            &call.bot.user_id,
            &call.tool_name,
            &call.arguments,
        )
        .await
    })
}

/// An external runtime may use the capability only on the active original
/// guest source. Assessment and connector execution share the hosted rules.
pub(crate) async fn guest_tools(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<GuestToolsRequest>,
) -> AppResult<Json<serde_json::Value>> {
    use crate::services::channel_guest_access::{guest_tools as tools, policy};
    let token = extract_bearer_token(&headers)?.ok_or_else(policy::denied)?;
    let claims = jwt::validate_guest_relay_data_token(&state.jwt_keys, &state.config, &token)?;
    if claims.exp <= Utc::now().timestamp() {
        return Err(AppError::TokenExpired);
    }
    let source = channel_relay_service::get_message(&state.db, &claims.inbound_message_id).await?;
    let turn = source.guest_relay.as_ref().ok_or_else(policy::denied)?;
    let route = load_active_conversation(&state, &claims.conversation_id).await?;
    let bot = load_active_bot(&state, &source).await?;
    if claims.platform != source.platform {
        return Err(policy::denied());
    }
    guest_relay::current_key(&state.db, &claims.api_key_id, &bot.user_id).await?;
    guest_relay::revalidate_delivery(
        &state.db,
        &source,
        &route,
        &bot,
        &claims.api_key_id,
        Some(true),
    )
    .await?;
    guest_relay::prove_meta_tool_participant(&state, &bot, &source).await?;
    if !state
        .per_channel_event_limiter
        .check_shared(&format!("guest-data:{}", source.id))
        .await?
    {
        return Err(AppError::RateLimited);
    }
    let result = match request {
        GuestToolsRequest::List => {
            let tools: Vec<_> = tools::definitions_for_turn(&state.db, turn, &bot.user_id)
                .await?
                .into_iter()
                .map(|definition| {
                    serde_json::json!({
                        "name": definition.name,
                        "description": definition.description,
                        "inputSchema": definition.input_schema,
                    })
                })
                .collect();
            serde_json::json!({"tools": tools})
        }
        GuestToolsRequest::Call {
            request_id,
            tool_name,
            arguments,
        } => {
            let call = GuestToolCall {
                db: state.db.clone(),
                source,
                route,
                bot,
                expires_at: claims.exp,
                request_id: request_id.to_string(),
                tool_name,
                arguments,
            };
            crate::services::transaction_service::run_db_only(&state.db, &call, execute_guest_tool)
                .await?
        }
    };
    Ok(Json(result))
}

async fn load_active_conversation(
    state: &AppState,
    conversation_id: &str,
) -> AppResult<ChannelConversation> {
    state
        .db
        .collection::<ChannelConversation>(CONVERSATIONS)
        .find_one(doc! { "_id": conversation_id, "is_active": true, "retired_by_transfer": { "$ne": true } })
        .await?
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "Conversation not found or inactive: {conversation_id}"
            ))
        })
}

async fn load_active_api_key(state: &AppState, api_key_id: &str) -> AppResult<ApiKey> {
    let api_key = state
        .db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! { "_id": api_key_id })
        .await?
        .ok_or_else(|| AppError::Unauthorized("API key not found".to_string()))?;

    crate::services::key_service::require_ordinary_purpose(api_key.purpose)?;
    let expired = api_key.expires_at.is_some_and(|exp| exp <= Utc::now());
    if !api_key.is_active
        || expired
        || !crate::services::key_service::client_keys::allowed(&state.db, &api_key, None).await?
    {
        return Err(AppError::Unauthorized("API key is inactive".to_string()));
    }

    Ok(api_key)
}

async fn load_active_bot(state: &AppState, original: &ChannelMessage) -> AppResult<ChannelBot> {
    let channel_bot_id = original.channel_bot_id.as_deref().ok_or_else(|| {
        AppError::Internal(
            "bot-backed conversation is missing channel_bot_id on its message row".to_string(),
        )
    })?;
    let bot = channel_bot_service::get_bot(&state.db, channel_bot_id).await?;
    crate::services::platform_bot_authority::require_personal_routes(&state.db, &bot.id).await?;
    if !bot.is_active || bot.status == "suspended" {
        return Err(AppError::ChannelBotInactive(
            "Bot has been deactivated".to_string(),
        ));
    }
    Ok(bot)
}

fn validate_message_bot_scope(
    message: &ChannelMessage,
    conversation: &ChannelConversation,
    bot: &ChannelBot,
) -> AppResult<()> {
    if message.channel_bot_id.as_deref() != Some(bot.id.as_str())
        || conversation.channel_bot_id.as_deref() != Some(bot.id.as_str())
    {
        return Err(AppError::Conflict(
            "Channel relay message bot scope does not match its active conversation".to_string(),
        ));
    }

    if message.platform != bot.platform || conversation.platform != bot.platform {
        return Err(AppError::Conflict(
            "Channel relay message platform does not match its active bot".to_string(),
        ));
    }

    if message.user_id != bot.user_id || conversation.user_id != bot.user_id {
        return Err(AppError::Conflict(
            "Channel relay message owner does not match its active bot".to_string(),
        ));
    }

    Ok(())
}

fn reply_token_use(claims: &jwt::RelayReplyClaims) -> AppResult<ReplyTokenUse> {
    // Pad `exp_at` beyond the validator's clock-skew tolerance so the TTL
    // index never GCs a usage record while the same JWT would still pass
    // validation on a skewed verifier. `REPLY_TOKEN_USE_TTL_BUFFER_SECS`
    // covers both the validator's `exp + RELAY_REPLY_CLOCK_SKEW_SECS`
    // acceptance window and MongoDB's 60s TTL-monitor sweep interval.
    let exp_at = chrono::DateTime::from_timestamp(claims.exp + REPLY_TOKEN_USE_TTL_BUFFER_SECS, 0)
        .ok_or_else(|| AppError::Unauthorized("Invalid relay reply token".to_string()))?;
    Ok(ReplyTokenUse {
        id: claims.jti.clone(),
        exp_at,
        api_key_id: claims.api_key_id.clone(),
        conversation_id: claims.conversation_id.clone(),
        consumed_at: Utc::now(),
    })
}

fn thread_reply_token_use(
    claims: &jwt::RelayReplyClaims,
) -> AppResult<crate::services::channel_thread_service::delivery::ThreadReplyToken<'_>> {
    claims.require_unexpired()?;
    Ok(
        crate::services::channel_thread_service::delivery::ThreadReplyToken {
            usage: reply_token_use(claims)?,
            claims,
        },
    )
}

fn guest_reply_use_id(source_id: &str) -> String {
    format!("guest-relay:{source_id}")
}

fn reply_dispatch_guard(
    db: &mongodb::Database,
    source: &ChannelMessage,
    route: &ChannelConversation,
    bot: &ChannelBot,
    key_id: &str,
    claims: Option<&ValidatedReplyClaims>,
    durable_attempt: bool,
) -> Option<crate::services::channel_platform::PostEffectGuard> {
    if source.guest_relay.is_none() && (claims.is_none() || durable_attempt) {
        return None;
    }
    let data = std::sync::Arc::new((
        db.clone(),
        source.clone(),
        route.clone(),
        bot.clone(),
        key_id.to_owned(),
        claims.map(|validated| validated.0.clone()),
        tokio::sync::Mutex::new(false),
    ));
    Some(std::sync::Arc::new(move || {
        let data = data.clone();
        Box::pin(async move {
            let (db, source, route, bot, key_id, claims, consumed) = data.as_ref();
            let mut consumed = consumed.lock().await;
            guest_relay::revalidate_effect(db, source, route, bot, key_id).await?;
            if *consumed {
                return Ok(());
            }
            if let Some(claims) = claims {
                claims.require_unexpired()?;
            }
            let usage = if source.guest_relay.is_some() {
                let now = Utc::now();
                ReplyTokenUse {
                    id: guest_reply_use_id(&source.id),
                    exp_at: now + chrono::Duration::days(30),
                    api_key_id: key_id.clone(),
                    conversation_id: route.id.clone(),
                    consumed_at: now,
                }
            } else {
                reply_token_use(
                    claims
                        .as_deref()
                        .ok_or_else(|| AppError::Unauthorized("Reply token required".into()))?,
                )?
            };
            channel_relay_service::consume_reply_token_use(db, &usage, &source.user_id).await?;
            *consumed = true;
            Ok(())
        })
    }))
}

async fn reply_token_has_been_consumed(state: &AppState, jti: &str) -> AppResult<bool> {
    Ok(state
        .db
        .collection::<ReplyTokenUse>(REPLY_TOKEN_USES)
        .find_one(doc! { "_id": jti })
        .await?
        .is_some())
}

async fn check_message_edit_rate_limit(
    state: &AppState,
    outbound_message_id: &str,
) -> AppResult<()> {
    if !state
        .per_message_edit_limiter
        .check_shared(outbound_message_id)
        .await?
    {
        tracing::warn!(
            outbound_message_id = %outbound_message_id,
            "Per-message edit rate limit exceeded"
        );
        return Err(AppError::RateLimited);
    }

    Ok(())
}

#[cfg(test)]
async fn resolve_reply_token_context(
    state: &AppState,
    token: &str,
    body: &AsyncReplyRequest,
) -> AppResult<ReplyRequestContext> {
    resolve_reply_token_context_classified(state, token, body)
        .await
        .map_err(|failure| failure.error)
}

async fn resolve_reply_token_context_classified(
    state: &AppState,
    token: &str,
    body: &AsyncReplyRequest,
) -> Result<ReplyRequestContext, ReplyContextError> {
    resolve_reply_token_message_context_classified(state, token, &body.message_id, true, true).await
}

async fn resolve_reply_token_message_context(
    state: &AppState,
    token: &str,
    message_id: &str,
    is_reply: bool,
) -> AppResult<ReplyRequestContext> {
    resolve_reply_token_message_context_classified(state, token, message_id, is_reply, false)
        .await
        .map_err(|failure| failure.error)
}

async fn resolve_reply_token_message_context_classified(
    state: &AppState,
    token: &str,
    message_id: &str,
    is_reply: bool,
    reject_used: bool,
) -> Result<ReplyRequestContext, ReplyContextError> {
    let claims = jwt::validate_channel_reply_token(&state.jwt_keys, &state.config, token)?;
    let result: ReplyResult<ReplyRequestContext> = async {
        if reject_used && reply_token_has_been_consumed(state, &claims.jti).await? {
            return Err(AppError::Unauthorized("Reply token already used".into()).into());
        }
        let original = channel_relay_service::get_message(&state.db, message_id).await?;
        if claims.inbound_message_id != message_id || original.direction != "inbound" {
            return Err(
                (AppError::Unauthorized("Reply token message_id mismatch".to_string())).into(),
            );
        }

        let conversation = load_active_conversation(state, &original.conversation_id)
            .await
            .map_err(ReplyError::authority)?;
        if claims.conversation_id != conversation.id || original.conversation_id != conversation.id
        {
            return Err(
                (AppError::Unauthorized("Reply token conversation mismatch".to_string())).into(),
            );
        }

        // Device conversations have no bot and no reply surface (ADR-013).
        // Reject with the shared device error before `load_active_bot` would
        // surface an `Internal` 500 on the missing `channel_bot_id`.
        if is_device_reply_forbidden(&original.platform, &conversation.platform) {
            return Err((AppError::DeviceChannelReplyNotAllowed).into());
        }

        // Legacy chat tokens do not re-check conversation assignment. The token
        // was minted for this specific inbound message; allowing the agent who
        // received that callback to complete its reply — even if the
        // conversation has since been reassigned — avoids dropping in-flight
        // LLM responses. Scope narrowness is enforced by the token's other
        // bindings (conversation_id, inbound_message_id) and by the live
        // `api_key.is_active` re-check below. Adapters with durable reply attempts
        // additionally revalidate the current route before accepting a retry.
        let api_key = load_active_api_key(state, &claims.api_key_id).await?;
        let bot = load_active_bot(state, &original)
            .await
            .map_err(ReplyError::authority)?;
        validate_message_bot_scope(&original, &conversation, &bot).map_err(ReplyError::target)?;

        if claims.platform != conversation.platform {
            return Err(
                (AppError::Unauthorized("Reply token platform mismatch".to_string())).into(),
            );
        }

        guest_relay::revalidate_delivery(
            &state.db,
            &original,
            &conversation,
            &bot,
            &api_key.id,
            Some(claims.aud == jwt::GUEST_RELAY_REPLY_AUDIENCE),
        )
        .await?;
        if !is_reply && original.guest_relay.is_some() {
            return Err(AppError::Forbidden(
                "Guest relay messages do not expose attachments".into(),
            )
            .into());
        }
        let adapter = resolve_adapter(&bot.platform, &state.token_exchange_cache)?;
        if adapter.persists_reply_attempt()
            && (original.agent_api_key_id.as_deref() != Some(&claims.api_key_id)
                || conversation.agent_api_key_id != claims.api_key_id)
        {
            return Err(
                (AppError::Unauthorized("Email reply route has been reassigned".into())).into(),
            );
        }

        Ok(ReplyRequestContext {
            original,
            conversation,
            attributed_api_key_id: api_key.id,
            validated_bot: Some(bot),
            reply_claims: None,
        })
    }
    .await;
    match result {
        Ok(mut context) => {
            context.reply_claims = Some(ValidatedReplyClaims(Box::new(claims)));
            Ok(context)
        }
        Err(failure) => Err(ReplyContextError {
            reply_claims: Some(ValidatedReplyClaims(Box::new(claims))),
            ..failure.into()
        }),
    }
}

/// Reject relay access tokens (`X-NyxID-User-Token`) on the reply/edit paths.
///
/// A relay token carries the originating agent key's id, so without this guard
/// it would satisfy the `conversation.agent_api_key_id == caller_api_key_id`
/// check and be able to post/edit bot replies. Relay tokens are a first-party
/// bearer credential that leaves NyxID's trust boundary and are scoped to
/// proxy/LLM only; replying must use a real agent API key or the per-callback
/// reply token (both documented in CHANNEL_BOT_RELAY.md).
fn reject_relay_auth(auth_user: &AuthUser) -> AppResult<()> {
    if crate::services::assistant_service_execution::is_shared_auth(auth_user) {
        return Err(AppError::Forbidden(
            "Shared agents must use an explicitly allowed chat post".into(),
        ));
    }
    if auth_user.auth_method == crate::mw::auth::AuthMethod::Relay {
        return Err(AppError::Forbidden(
            "Relay tokens cannot post channel replies; use the agent API key or the per-callback reply token".to_string(),
        ));
    }
    Ok(())
}

async fn resolve_api_key_reply_context(
    state: &AppState,
    auth_user: &AuthUser,
    body: &AsyncReplyRequest,
) -> AppResult<ReplyRequestContext> {
    resolve_api_key_reply_context_classified(state, auth_user, body)
        .await
        .map_err(|failure| failure.error)
}

async fn resolve_api_key_reply_context_classified(
    state: &AppState,
    auth_user: &AuthUser,
    body: &AsyncReplyRequest,
) -> ReplyResult<ReplyRequestContext> {
    reject_relay_auth(auth_user)?;
    if auth_user.auth_method != AuthMethod::ApiKey {
        return Err((AppError::Forbidden("Agent API key required".into())).into());
    }

    let original = channel_relay_service::get_message(&state.db, &body.message_id).await?;
    let conversation = load_active_conversation(state, &original.conversation_id)
        .await
        .map_err(ReplyError::authority)?;

    let caller_api_key_id = auth_user.api_key_id.as_deref().ok_or_else(|| {
        AppError::Forbidden("This endpoint requires API key authentication".to_string())
    })?;

    if conversation.agent_api_key_id != caller_api_key_id {
        return Err((AppError::Forbidden(
            "API key is not the assigned agent for this conversation".to_string(),
        ))
        .into());
    }

    load_active_api_key(state, caller_api_key_id).await?;
    if original.guest_relay.as_ref().is_some_and(|turn| {
        turn.audience == crate::services::channel_guest_access::AnswerAudience::Private
    }) {
        return Err(AppError::Forbidden(
            "A private guest reply requires its per-message reply token".into(),
        )
        .into());
    }
    Ok(ReplyRequestContext {
        original,
        conversation,
        attributed_api_key_id: caller_api_key_id.to_string(),
        validated_bot: None,
        reply_claims: None,
    })
}

async fn resolve_reply_token_edit_context(
    state: &AppState,
    token: &str,
    body: &UpdateReplyRequest,
) -> AppResult<EditRequestContext> {
    let claims = jwt::validate_channel_reply_token(&state.jwt_keys, &state.config, token)?;

    let use_id = if claims.aud == jwt::GUEST_RELAY_REPLY_AUDIENCE {
        guest_reply_use_id(&claims.inbound_message_id)
    } else {
        claims.jti.clone()
    };
    if !reply_token_has_been_consumed(state, &use_id).await? {
        return Err(AppError::Unauthorized(
            "reply token must be used to send before it can edit".to_string(),
        ));
    }

    // The lookup itself binds the row to the token's key, conversation and
    // inbound anchor.
    let outbound = channel_relay_service::get_outbound_reply_for_inbound(
        &state.db,
        &claims.api_key_id,
        &claims.conversation_id,
        &claims.inbound_message_id,
        &body.message_id,
        body.outbound_message_id.as_deref(),
    )
    .await?;
    let conversation = load_active_conversation(state, &outbound.conversation_id).await?;

    if claims.platform != outbound.platform || claims.platform != conversation.platform {
        return Err(AppError::Unauthorized(
            "Reply token platform mismatch".to_string(),
        ));
    }

    if is_device_reply_forbidden(&outbound.platform, &conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }

    let api_key = load_active_api_key(state, &claims.api_key_id).await?;
    let bot = load_active_bot(state, &outbound).await?;
    if (claims.aud == jwt::GUEST_RELAY_REPLY_AUDIENCE) != outbound.guest_relay.is_some() {
        return Err(AppError::Forbidden(
            "Reply token does not match the delivered message".into(),
        ));
    }

    Ok(EditRequestContext {
        outbound,
        conversation,
        bot,
        attributed_api_key_id: api_key.id,
        row_pinned: true,
    })
}

async fn resolve_api_key_edit_context(
    state: &AppState,
    auth_user: &AuthUser,
    body: &UpdateReplyRequest,
) -> AppResult<EditRequestContext> {
    reject_relay_auth(auth_user)?;

    let caller_api_key_id = auth_user.api_key_id.as_deref().ok_or_else(|| {
        AppError::Forbidden("This endpoint requires API key authentication".to_string())
    })?;

    let outbound = channel_relay_service::get_outbound_message_for_api_key(
        &state.db,
        caller_api_key_id,
        &body.message_id,
        body.outbound_message_id.as_deref(),
    )
    .await?;
    let conversation = load_active_conversation(state, &outbound.conversation_id).await?;

    if conversation.agent_api_key_id != caller_api_key_id {
        return Err(AppError::Forbidden(
            "API key is not the assigned agent for this conversation".to_string(),
        ));
    }

    if is_device_reply_forbidden(&outbound.platform, &conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }

    let bot = load_active_bot(state, &outbound).await?;

    if outbound.guest_relay.as_ref().is_some_and(|turn| {
        turn.audience == crate::services::channel_guest_access::AnswerAudience::Private
    }) {
        return Err(AppError::Forbidden(
            "A private guest edit requires its per-message reply token".into(),
        ));
    }

    Ok(EditRequestContext {
        outbound,
        conversation,
        bot,
        attributed_api_key_id: caller_api_key_id.to_string(),
        row_pinned: body.outbound_message_id.is_some(),
    })
}

pub(crate) async fn resolve_reply_request_context(
    state: &AppState,
    headers: &HeaderMap,
    auth_user: Option<&AuthUser>,
    body: &AsyncReplyRequest,
) -> AppResult<ReplyRequestContext> {
    resolve_reply_request_context_classified(state, headers, auth_user, body)
        .await
        .map_err(|failure| failure.error)
}

async fn resolve_reply_request_context_classified(
    state: &AppState,
    headers: &HeaderMap,
    auth_user: Option<&AuthUser>,
    body: &AsyncReplyRequest,
) -> Result<ReplyRequestContext, ReplyContextError> {
    if let Some(token) = extract_bearer_token(headers)?
        && token_targets_reply_audience(&token)
    {
        return resolve_reply_token_context_classified(state, &token, body).await;
    }

    let auth_user = auth_user.ok_or_else(|| {
        AppError::Unauthorized("API key or relay reply token required".to_string())
    })?;
    resolve_api_key_reply_context_classified(state, auth_user, body)
        .await
        .map_err(Into::into)
}

async fn resolve_edit_request_context(
    state: &AppState,
    headers: &HeaderMap,
    auth_user: Option<&AuthUser>,
    body: &UpdateReplyRequest,
) -> AppResult<EditRequestContext> {
    if let Some(token) = extract_bearer_token(headers)?
        && token_targets_reply_audience(&token)
    {
        return resolve_reply_token_edit_context(state, &token, body).await;
    }

    let auth_user = auth_user.ok_or_else(|| {
        AppError::Unauthorized("API key or relay reply token required".to_string())
    })?;
    resolve_api_key_edit_context(state, auth_user, body).await
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub(crate) async fn check_initiate_rate_limit(
    state: &AppState,
    conversation_id: &str,
) -> AppResult<()> {
    if !state
        .per_conversation_initiate_limiter
        .check_shared(conversation_id)
        .await?
    {
        return Err(AppError::RateLimited);
    }
    Ok(())
}

async fn resolve_initiated_context(
    state: &AppState,
    auth_user: &AuthUser,
    conversation_id: &str,
) -> AppResult<(
    ChannelConversation,
    ChannelBot,
    Box<dyn crate::services::channel_platform::PlatformAdapter>,
)> {
    reject_relay_auth(auth_user)?;
    if auth_user.auth_method != AuthMethod::ApiKey {
        super::login_client_context::require_first_party_human(auth_user)?;
    }
    let conversation = load_active_conversation(state, conversation_id).await?;
    if auth_user.auth_method == AuthMethod::ApiKey {
        let key_id = auth_user
            .api_key_id
            .as_deref()
            .ok_or_else(|| AppError::Forbidden("Agent API key required".to_string()))?;
        if conversation.agent_api_key_id != key_id {
            return Err(AppError::Forbidden(
                "API key is not the assigned agent for this conversation".to_string(),
            ));
        }
        load_active_api_key(state, key_id).await?;
    } else {
        let access = org_service::resolve_owner_access(
            &state.db,
            &auth_user.user_id.to_string(),
            &conversation.user_id,
        )
        .await?;
        if !access.can_write() {
            return Err(AppError::Forbidden(
                "Write access to the conversation owner is required".to_string(),
            ));
        }
    }
    if !conversation.allow_agent_initiated {
        return Err(AppError::ChannelAgentInitiateNotAllowed);
    }
    if conversation.platform == "device" {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }
    // Unknown legacy platforms retain the original lookup and error ordering.
    let adapter = resolve_adapter(&conversation.platform, &state.token_exchange_cache);
    if !channel_send_service::is_addressable(&conversation, adapter.as_deref().ok()) {
        return Err(AppError::ChannelConversationNotAddressable);
    }
    let bot_id = conversation
        .channel_bot_id
        .as_deref()
        .ok_or_else(|| AppError::ChannelBotNotFound("Conversation has no bot".to_string()))?;
    let bot = channel_bot_service::get_bot(&state.db, bot_id).await?;
    crate::services::platform_bot_authority::require_personal_routes(&state.db, &bot.id).await?;
    if !bot.is_active || bot.status == "suspended" {
        return Err(AppError::ChannelBotInactive(
            "Bot has been deactivated".to_string(),
        ));
    }
    validate_conversation_bot_scope(&conversation, &bot)?;
    Ok((conversation, bot, adapter?))
}

fn validate_conversation_bot_scope(
    conversation: &ChannelConversation,
    bot: &ChannelBot,
) -> AppResult<()> {
    if conversation.channel_bot_id.as_deref() != Some(&bot.id)
        || conversation.platform != bot.platform
        || conversation.user_id != bot.user_id
    {
        return Err(AppError::Conflict(
            "Conversation scope does not match its active bot".to_string(),
        ));
    }
    Ok(())
}

/// POST /api/v1/channel-relay/send. Parse only enough to key admission before
/// invoking AuthUser: no authentication or resource lookup precedes the limiter.
#[utoipa::path(
    post, path = "/api/v1/channel-relay/send",
    operation_id = "channel_relay_send",
    request_body = SendMessageRequest,
    responses((status = 200, body = AsyncReplyResponse)),
    tag = "Channel relay"
)]
pub async fn send_message(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<AsyncReplyResponse>> {
    let (mut parts, body) = request.into_parts();
    let Json(body) =
        Json::<SendMessageRequest>::from_request(Request::from_parts(parts.clone(), body), &state)
            .await
            .map_err(|rejection| AppError::ValidationError(rejection.body_text()))?;
    uuid::Uuid::parse_str(&body.conversation_id)
        .map_err(|_| AppError::ValidationError("conversation_id must be a UUID".to_string()))?;
    check_initiate_rate_limit(&state, &body.conversation_id).await?;
    let auth_user = AuthUser::from_request_parts(&mut parts, &state).await?;
    let (conversation, bot, adapter) =
        resolve_initiated_context(&state, &auth_user, &body.conversation_id).await?;
    deliver_initiated_message(
        &state,
        &parts.headers,
        &auth_user,
        &conversation,
        &bot,
        body,
        adapter.as_ref(),
    )
    .await
    .map(Json)
}

pub(crate) async fn deliver_initiated_message(
    state: &AppState,
    headers: &HeaderMap,
    auth_user: &AuthUser,
    conversation: &ChannelConversation,
    bot: &ChannelBot,
    body: SendMessageRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<AsyncReplyResponse> {
    deliver_initiated_inner(
        state,
        headers,
        auth_user,
        conversation,
        bot,
        body,
        adapter,
        None,
    )
    .await
}

pub(crate) async fn deliver_prepared_initiated_message(
    state: &AppState,
    headers: &HeaderMap,
    auth_user: &AuthUser,
    conversation: &ChannelConversation,
    bot: &ChannelBot,
    outbound: OutboundReply,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<AsyncReplyResponse> {
    let body = SendMessageRequest {
        conversation_id: conversation.id.clone(),
        idempotency_key: None,
        message: AsyncReplyBody {
            text: outbound.text.clone(),
            metadata: outbound.metadata.clone(),
            attachments: Vec::new(),
        },
    };
    deliver_initiated_inner(
        state,
        headers,
        auth_user,
        conversation,
        bot,
        body,
        adapter,
        Some(outbound),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn deliver_initiated_inner(
    state: &AppState,
    headers: &HeaderMap,
    auth_user: &AuthUser,
    conversation: &ChannelConversation,
    bot: &ChannelBot,
    body: SendMessageRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
    prepared: Option<OutboundReply>,
) -> AppResult<AsyncReplyResponse> {
    // Keep this multi-stage delivery future on the heap. Its callers include
    // Tokio workers and nested image/automation delivery on normal stacks.
    Box::pin(async move {
        if crate::services::assistant_service_execution::is_shared_auth(auth_user) {
            return Err(AppError::Forbidden(
                "Shared agents must use an explicitly allowed chat post".into(),
            ));
        }
        let capabilities =
            adapter.conversation_capabilities(&conversation.platform_conversation_id);
        if !capabilities.outbound.initiated_send {
            return Err(AppError::ChannelPlatformSendUnsupported);
        }
        if let Some(outbound) = &prepared {
            validate_prepared_reply(outbound, adapter)?;
            if outbound.attachments.iter().any(|attachment| {
                attachment.bytes.len() as u64 > state.config.channel_media_max_bytes
            }) {
                return Err(AppError::ChannelMediaTooLarge);
            }
        } else {
            validate_reply_for_adapter(&body.message, adapter)?;
        }
        validate_target_media(&body.message, prepared.as_ref(), &capabilities)?;
        // These are relay-internal interaction credentials, not durable target/thread IDs.
        if body
            .message
            .metadata
            .as_ref()
            .and_then(|m| m.get("interaction_thread_id"))
            .is_some()
        {
            return Err(AppError::ValidationError(
                "Initiated sends cannot use interaction follow-up tokens".to_string(),
            ));
        }
        if body
            .message
            .metadata
            .as_ref()
            .is_some_and(|m| m.get("card").is_some() && !adapter.supports_reply_metadata(m))
        {
            return Err(AppError::ValidationError(
                "This platform does not support metadata.card".to_string(),
            ));
        }
        if body
            .idempotency_key
            .as_ref()
            .is_some_and(|key| key.is_empty() || key.chars().count() > 128)
        {
            return Err(AppError::ValidationError(
                "idempotency_key must contain 1 to 128 characters".to_string(),
            ));
        }
        let attachment_kinds: Vec<_> = prepared.as_ref().map_or_else(
            || body.message.attachments.iter().map(|a| a.kind).collect(),
            |outbound| outbound.attachments.iter().map(|a| a.kind).collect(),
        );
        let claim = if let Some(key) = &body.idempotency_key {
            let fingerprint = channel_send_service::delivery_fingerprint(
                body.message.text.as_deref(),
                body.message.metadata.as_ref(),
                &body.message.attachments,
                state.config.channel_media_max_bytes,
            )?;
            match channel_send_service::claim_send(&state.db, &conversation.id, key, &fingerprint)
                .await?
            {
                channel_send_service::ClaimResult::Claimed(claim) => Some(claim),
                channel_send_service::ClaimResult::Sent {
                    message_id,
                    platform_message_id,
                } => {
                    return Ok(AsyncReplyResponse {
                        message_id,
                        platform_message_id,
                        delivered_as: None,
                    });
                }
            }
        } else {
            None
        };

        let billing = crate::services::channel_billing_service::ChannelBilling::for_bot(
            &state.db,
            &state.billing,
            bot,
            auth_user.api_key_id.as_deref(),
        );
        let send_result = async {
            crate::services::ownership_transfer_service::require_current_bot(&state.db, bot)
                .await?;
            let mut outbound = match prepared {
                Some(outbound) => outbound,
                None => OutboundReply {
                    attachments: channel_media_service::materialize(
                        &body.message.attachments,
                        state.config.channel_media_max_bytes,
                    )
                    .await?,
                    text: body.message.text,
                    metadata: body.message.metadata,
                    reply_to_platform_message_id: None,
                },
            };
            outbound.reply_to_platform_message_id = None;
            let token = crate::services::channel_credentials::resolve_bot_token(
                &state.db,
                &state.encryption_keys,
                adapter,
                bot,
            )
            .await?;
            let platform_secrets = if bot.credential_source == "platform" {
                Some(
                    crate::services::channel_managed::build_verify_secrets(
                        &state.db,
                        &state.encryption_keys,
                        adapter,
                        bot,
                    )
                    .await?,
                )
            } else {
                None
            };
            crate::services::channel_platform::revalidate_post_effect().await?;
            adapter
                .send_reply_outcome(
                    &state.http_client,
                    &crate::services::channel_platform::BotCredentials {
                        billing: billing.as_ref(),
                        token: &token,
                        platform_bot_id: Some(&bot.platform_bot_id),
                        platform_secrets: platform_secrets.as_ref(),
                    },
                    &conversation.platform_conversation_id,
                    &outbound,
                )
                .await
        }
        .await;
        let mut outcome = match send_result {
            Ok(outcome) => outcome,
            Err(error) => {
                if crate::services::channel_billing_service::blocks_channel(&error)
                    && crate::services::channel_billing_service::suspend(
                        &crate::services::channel_inbound_service::InboundDeps::from(state),
                        bot,
                        adapter,
                    )
                    .await
                    .is_err()
                {
                    tracing::warn!(bot_id = %bot.id, "X billing suspension cleanup will retry");
                }
                if let Some(claim) = &claim
                    && !billing
                        .as_ref()
                        .is_some_and(|context| context.has_forwarded())
                {
                    channel_send_service::release_send(&state.db, claim).await?;
                }
                return Err(error);
            }
        };
        if let Some(observation) = &mut outcome.observation {
            observation.waba_id = bot.app_id.clone();
        }
        let platform_message_id = outcome.final_id;
        let delivered_as = outcome
            .delivered_kinds
            .as_ref()
            .map(|kinds| kinds.iter().map(|kind| kind.as_str().to_owned()).collect());
        let attachment_kinds = outcome.delivered_kinds.unwrap_or(attachment_kinds);
        let content_type = attachment_kinds
            .first()
            .map_or("text", |kind| kind.as_str());
        crate::services::channel_bot_service::record_outbound_outcome(
            &state.db,
            &bot.id,
            outcome.error.as_ref(),
        )
        .await;
        // After upstream acceptance, retain pending claims on persistence failure.
        // An uncertain outcome must never automatically dispatch a second copy.
        let stored = channel_relay_service::store_outbound_message(
            &state.db,
            &bot.id,
            &conversation.id,
            &bot.user_id,
            &bot.platform,
            &conversation.agent_api_key_id,
            None,
            platform_message_id.as_deref(),
            Some(&conversation.platform_conversation_id),
            content_type,
            outcome.observation,
        )
        .await?;
        if let Some(error) = outcome.error {
            return Err(error);
        }
        if let Some(claim) = &claim {
            channel_send_service::complete_send(
                &state.db,
                claim,
                &stored.id,
                platform_message_id.as_deref(),
            )
            .await?;
        }
        audit_service::log_async(
            state.db.clone(),
            Some(auth_user.user_id.to_string()),
            "channel_message_initiated".to_string(),
            Some(serde_json::json!({
                "conversation_id": conversation.id, "platform": bot.platform,
                "channel_bot_id": bot.id, "agent_api_key_id": conversation.agent_api_key_id,
                "attachment_kinds": attachment_kinds, "attachment_count": attachment_kinds.len(),
            })),
            None,
            header_value(headers, "user-agent"),
            auth_user.api_key_id.clone(),
            auth_user.api_key_name.clone(),
        );
        let conversation_hash = hash_conversation_id(&conversation.platform_conversation_id);
        if should_sample_event("channel.reply_sent", &conversation_hash, 10) {
            let tele = TelemetryContext::from_request_headers(headers);
            emit_event(
                state.telemetry.as_deref(),
                &bot.user_id,
                auth_user.api_key_id.as_deref(),
                &tele,
                TelemetryEvent::ChannelReplySent {
                    platform: bot.platform.clone(),
                    reply_mode: "initiated".to_string(),
                    agent_api_key_id: Some(hash_short_id(&conversation.agent_api_key_id)),
                },
            )
            .await;
        }
        Ok(AsyncReplyResponse {
            message_id: stored.id,
            platform_message_id,
            delivered_as,
        })
    })
    .await
}

/// GET /api/v1/channel-relay/conversations: active assignments for this agent only.
#[utoipa::path(
    get, path = "/api/v1/channel-relay/conversations",
    operation_id = "channel_relay_list_agent_conversations",
    params(ListMessagesQuery),
    responses((status = 200, body = AgentConversationListResponse)),
    tag = "Channel relay"
)]
pub async fn list_agent_conversations(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(params): Query<ListMessagesQuery>,
) -> AppResult<Json<AgentConversationListResponse>> {
    if auth_user.auth_method != AuthMethod::ApiKey {
        return Err(AppError::Forbidden(
            "This endpoint requires API key authentication".to_string(),
        ));
    }
    let key_id = auth_user
        .api_key_id
        .as_deref()
        .ok_or_else(|| AppError::Forbidden("Agent API key required".to_string()))?;
    load_active_api_key(&state, key_id).await?;
    let page = params.page.max(1);
    let per_page = params.per_page.clamp(1, 100);
    let (rows, total) =
        channel_send_service::list_agent_conversations(&state.db, key_id, page, per_page).await?;
    let conversations = rows
        .into_iter()
        .map(|row| {
            let adapter = resolve_adapter(&row.platform, &state.token_exchange_cache).ok();
            AgentConversationItem {
                addressable: channel_send_service::is_addressable(&row, adapter.as_deref()),
                capabilities: adapter
                    .as_ref()
                    .map(|a| a.conversation_capabilities(&row.platform_conversation_id))
                    .unwrap_or_else(crate::services::channel_adapters::unavailable_capabilities),
                id: row.id,
                platform: row.platform,
                platform_conversation_type: row.platform_conversation_type,
                allow_agent_initiated: row.allow_agent_initiated,
                last_message_at: row.last_message_at.map(|time| time.to_rfc3339()),
            }
        })
        .collect();
    Ok(Json(AgentConversationListResponse {
        conversations,
        total,
        page,
        per_page,
    }))
}

/// POST /api/v1/channel-relay/reply
///
/// Send an asynchronous reply to a platform conversation. The agent identifies
/// the original inbound message by `message_id` and provides the reply text.
pub async fn async_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    OptionalAuthUser(auth_user): OptionalAuthUser,
    Json(body): Json<AsyncReplyRequest>,
) -> AppResult<Json<AsyncReplyResponse>> {
    let context =
        match resolve_reply_request_context_classified(&state, &headers, auth_user.as_ref(), &body)
            .await
        {
            Ok(context) => context,
            Err(failure) => {
                if body.thread_reply {
                    record_thread_preflight_failure(
                        &state,
                        auth_user.as_ref(),
                        &body.message_id,
                        &failure,
                    )
                    .await;
                }
                return Err(failure.error);
            }
        };
    if is_device_reply_forbidden(&context.original.platform, &context.conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }
    let adapter = reply_adapter(&state, &context)?;
    deliver_async_reply(&state, &headers, context, body, adapter.as_ref()).await
}

async fn record_thread_preflight_failure(
    state: &AppState,
    auth: Option<&AuthUser>,
    source: &str,
    failure: &ReplyContextError,
) {
    if failure.class.reason().is_none() {
        return;
    }
    // Failed authentication must not let arbitrary source IDs poison bot Health.
    // A verified callback capability or authenticated assigned key must bind
    // the retained ingress even when its live route has since been revoked.
    let Ok(original) = channel_relay_service::get_message(&state.db, source).await else {
        return;
    };
    let token_bound = failure.reply_claims.as_ref().is_some_and(|validated| {
        let claims = &validated.0;
        claims.require_unexpired().is_ok()
            && claims.inbound_message_id == original.id
            && claims.conversation_id == original.conversation_id
            && claims.platform == original.platform
            && original.agent_api_key_id.as_deref() == Some(&claims.api_key_id)
    });
    let key_bound = auth.is_some_and(|auth| {
        auth.auth_method == AuthMethod::ApiKey
            && reject_relay_auth(auth).is_ok()
            && auth.api_key_id.is_some()
            && auth.api_key_id == original.agent_api_key_id
    });
    if original.direction == "inbound"
        && (token_bound || key_bound)
        && let Some(bot) = original.channel_bot_id.as_deref()
    {
        if failure.class == ReplyFailure::Target
            && original
                .nyxbot_admission
                .as_ref()
                .is_some_and(|a| a.requires_org_notice)
            && crate::services::org_thread_notice::record_source_refusal(&state.db, bot, source)
                .await
        {
            return;
        }
        crate::services::channel_thread_service::gateway::record_failure(
            &state.db,
            bot,
            &original.user_id,
            source,
            failure.class,
            &failure.error,
        )
        .await;
    }
}

/// Test-only adapter substitution, keyed by channel bot id, so NyxBot's
/// production reply path can reach a mocked platform API.
#[cfg(test)]
pub(crate) static TEST_REPLY_ADAPTERS: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<
            String,
            std::sync::Arc<dyn crate::services::channel_platform::PlatformAdapter>,
        >,
    >,
> = std::sync::LazyLock::new(Default::default);

pub(crate) fn reply_adapter(
    state: &AppState,
    context: &ReplyRequestContext,
) -> AppResult<std::sync::Arc<dyn crate::services::channel_platform::PlatformAdapter>> {
    #[cfg(test)]
    if let Some(adapter) = context
        .original
        .channel_bot_id
        .as_deref()
        .and_then(|bot_id| TEST_REPLY_ADAPTERS.lock().unwrap().get(bot_id).cloned())
    {
        return Ok(adapter);
    }
    resolve_adapter(&context.conversation.platform, &state.token_exchange_cache)
        .map(std::sync::Arc::from)
}

/// POST /api/v1/channel-relay/thread-reply. A distinct endpoint prevents an
/// older replica from ignoring the target extension and sending to the parent.
pub async fn async_thread_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: OptionalAuthUser,
    Json(mut body): Json<AsyncReplyRequest>,
) -> AppResult<Json<AsyncReplyResponse>> {
    body.thread_reply = true;
    Box::pin(async_reply(State(state), headers, auth, Json(body))).await
}

async fn deliver_async_reply(
    state: &AppState,
    headers: &HeaderMap,
    context: ReplyRequestContext,
    body: AsyncReplyRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<Json<AsyncReplyResponse>> {
    deliver_reply(state, headers, context, body, adapter, None).await
}

/// Internal materialized media uses the same authority, billing, metadata,
/// provider send and persistence path as the public asynchronous reply API.
pub(crate) async fn deliver_prepared_reply(
    state: &AppState,
    headers: &HeaderMap,
    context: ReplyRequestContext,
    outbound: OutboundReply,
    thread_reply: bool,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<Json<AsyncReplyResponse>> {
    let body = AsyncReplyRequest {
        message_id: context.original.id.clone(),
        thread_reply,
        reply: AsyncReplyBody {
            text: outbound.text.clone(),
            metadata: outbound.metadata.clone(),
            attachments: Vec::new(),
        },
    };
    deliver_reply(state, headers, context, body, adapter, Some(outbound)).await
}

async fn prepare_reply_outbound(
    state: &AppState,
    original: &ChannelMessage,
    body: &AsyncReplyRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
    prepared: Option<OutboundReply>,
) -> AppResult<OutboundReply> {
    let mut outbound = match prepared {
        Some(outbound) => outbound,
        None => OutboundReply {
            attachments: channel_media_service::materialize(
                &body.reply.attachments,
                state.config.channel_media_max_bytes,
            )
            .await?,
            text: body.reply.text.clone(),
            metadata: body.reply.metadata.clone(),
            reply_to_platform_message_id: None,
        },
    };
    outbound.reply_to_platform_message_id = original.platform_message_id.clone();
    let interaction = guest_relay::open_reply_handle(&state.encryption_keys, original).await?;
    let thread = interaction
        .as_deref()
        .map(String::as_str)
        .or_else(|| crate::services::channel_image_audience::message_thread(original));
    adapter.reply_context(thread, original.created_at, &mut outbound.metadata);

    if channel_reply_plan::uses_relay_renderer(adapter.platform_id(), outbound.metadata.as_ref())
        && (!outbound.attachments.is_empty()
            || channel_reply_plan::has_structured_content(&outbound))
    {
        return channel_reply_plan::single_text_part(&outbound, adapter.platform_id());
    }
    Ok(outbound)
}

async fn deliver_reply(
    state: &AppState,
    headers: &HeaderMap,
    context: ReplyRequestContext,
    body: AsyncReplyRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
    prepared: Option<OutboundReply>,
) -> AppResult<Json<AsyncReplyResponse>> {
    let thread = body.thread_reply;
    let bot_id = context.original.channel_bot_id.clone();
    let owner = context.original.user_id.clone();
    let source = context.original.id.clone();
    let requires_notice = context
        .original
        .nyxbot_admission
        .as_ref()
        .is_some_and(|a| a.requires_org_notice);
    let mut failure_class = ReplyFailure::Transient;
    // Keep this multi-stage delivery future on the heap. Its callers include
    // Tokio workers and nested image/automation delivery on normal stacks.
    let result = Box::pin(async {
    let ReplyRequestContext {
        original,
        conversation,
        attributed_api_key_id,
        validated_bot,
        reply_claims,
    } = context;

    // Device channels are one-way (HTTP Event Gateway, NyxID#221 / ADR-013):
    // the spec explicitly says device events have no reply surface. Refuse
    // here before any bot lookup — device conversations carry no bot token
    // and no adapter.
    if is_device_reply_forbidden(&original.platform, &conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }

    let bot = match validated_bot {
        Some(bot) => bot,
        None => load_active_bot(state, &original).await.map_err(|error| {
            let failure = ReplyError::authority(error); failure_class = failure.class; failure.error
        })?,
    };

    validate_message_bot_scope(&original, &conversation, &bot).inspect_err(|_| {
        failure_class = ReplyFailure::Target;
    })?;
    crate::services::ownership_transfer_service::require_current_bot(&state.db, &bot).await.map_err(|error| {
        let failure = ReplyError::authority(error); failure_class = failure.class; failure.error
    })?;
    guest_relay::revalidate_delivery(
        &state.db, &original, &conversation, &bot, &attributed_api_key_id, None,
    ).await?;
    if original.guest_relay.is_some()
        && (body.thread_reply || body.reply.metadata.is_some() || !body.reply.attachments.is_empty()
            || prepared.as_ref().is_some_and(|reply| !reply.attachments.is_empty()))
    {
        return Err(AppError::Forbidden(
            "Guest relay replies accept text at the original message destination".into(),
        ));
    }
    // Validate reply content against the target platform's capabilities.
    // Runs after bot lookup so we can reject card-only replies destined
    // for platforms (Telegram/Discord) that would otherwise emit an empty
    // message downstream.
    if let Some(outbound) = &prepared {
        validate_prepared_reply(outbound, adapter)?;
        if outbound
            .attachments
            .iter()
            .any(|attachment| attachment.bytes.len() as u64 > state.config.channel_media_max_bytes)
        {
            return Err(AppError::ChannelMediaTooLarge);
        }
    } else if let Err(error) = validate_reply_for_adapter(&body.reply, adapter) {
        // Empty or malformed output may itself be a changed notice. The
        // original credential has already authenticated this inbound UUID.
        if thread && requires_notice {
            failure_class = ReplyFailure::Target;
            return Err(AppError::Conflict("thread_target_unavailable".into()));
        }
        return Err(error);
    }
    let bot_token = crate::services::channel_credentials::resolve_bot_token(
        &state.db,
        &state.encryption_keys,
        adapter,
        &bot,
    )
    .await?;

    // Use the actual platform conversation ID from the original inbound message
    // (not the route's configured value, which may be "*" for default routes).
    let platform_conversation_id = original
        .platform_conversation_id
        .as_deref()
        .unwrap_or(&conversation.platform_conversation_id);

    validate_target_media(
        &body.reply,
        prepared.as_ref(),
        &adapter.conversation_capabilities(platform_conversation_id),
    )?;

    let mut prepared = prepared;
    let ordinary_outbound = if !body.thread_reply {
        Some(prepare_reply_outbound(state, &original, &body, adapter, prepared.take()).await?)
    } else { None };

    // Send reply to platform
    let platform_secrets = if bot.credential_source == "platform" {
        Some(
            crate::services::channel_managed::build_verify_secrets(
                &state.db,
                &state.encryption_keys,
                adapter,
                &bot,
            )
            .await?,
        )
    } else {
        None
    };
    let billing = crate::services::channel_billing_service::ChannelBilling::for_bot(
        &state.db,
        &state.billing,
        &bot,
        Some(&attributed_api_key_id),
    );
    let thread_target = if body.thread_reply {
        let credentials = crate::services::channel_platform::BotCredentials {
            billing: billing.as_ref(),
            token: &bot_token,
            platform_bot_id: Some(&bot.platform_bot_id),
            platform_secrets: platform_secrets.as_ref(),
        };
        // Lark's format marker still describes the original literal notice.
        // Any other metadata must go through the existing notice refusal.
        let literal_notice = body.reply.metadata.is_none()
            || (matches!(adapter.platform_id(), "lark" | "feishu")
                && body.reply.metadata == Some(serde_json::json!({"text_format":"commonmark"})));
        let plain_text = if prepared.is_none() && body.reply.attachments.is_empty() && literal_notice {
            body.reply.text.as_deref()
        } else { None };
        let target = crate::services::channel_thread_service::gateway::reply_target(
            &state.db, adapter, &bot, &credentials, &original, plain_text,
        )
        .await.map_err(|failure| { failure_class = failure.class; failure.error })?;
        Some(target)
    } else { None };
    let outbound = match ordinary_outbound {
        Some(outbound) => outbound,
        None => prepare_reply_outbound(state, &original, &body, adapter, prepared.take()).await?,
    };

    if let Some(target) = thread_target {
        let credentials = crate::services::channel_platform::BotCredentials {
            billing: billing.as_ref(), token: &bot_token,
            platform_bot_id: Some(&bot.platform_bot_id), platform_secrets: platform_secrets.as_ref(),
        };
        let one_use = if let Some(validated) = &reply_claims {
            let claims = &validated.0;
            if claims.inbound_message_id != original.id || claims.api_key_id != attributed_api_key_id
                || claims.conversation_id != conversation.id || claims.platform != conversation.platform {
                return Err(AppError::Unauthorized("Reply token binding changed".into()));
            }
            Some(thread_reply_token_use(claims)?)
        } else { None };
        let outcome = crate::services::channel_thread_service::delivery::send_reply_with_token(
            &state.db,
            adapter,
            &bot,
            &credentials,
            &target,
            &outbound,
            one_use.as_ref(),
        )
        .await.map_err(|failure| { failure_class = failure.class; failure.error })?;
        failure_class = ReplyFailure::Transient; // The sender records its own dispatch outcome once.
        if let Some(error) = outcome.error {
            return Err(error);
        }
        let id = outcome
            .message_ids
            .last()
            .ok_or_else(|| AppError::Conflict("thread_target_unavailable".into()))?;
        let stored = state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .find_one(
                doc! {"channel_bot_id":&bot.id,"user_id":&bot.user_id,"direction":"outbound",
                "reply_to_message_id":&original.id,"platform_message_id":id},
            )
            .await?
            .ok_or_else(|| AppError::Conflict("thread_target_unavailable".into()))?;
        return Ok(Json(AsyncReplyResponse {
            message_id: stored.id,
            platform_message_id: Some(id.clone()),
            delivered_as: (!outcome.delivered_kinds.is_empty()).then(|| {
                outcome
                    .delivered_kinds
                    .iter()
                    .map(|kind| kind.as_str().to_owned())
                    .collect()
            }),
        }));
    }
    let mut stored_parts = None;
    let credentials = crate::services::channel_platform::BotCredentials {
        billing: billing.as_ref(),
        token: &bot_token,
        platform_bot_id: Some(&bot.platform_bot_id),
        platform_secrets: platform_secrets.as_ref(),
    };
    let parts = crate::services::channel_reply_plan::ordinary(
        &outbound,
        adapter.platform_id(),
        platform_conversation_id,
    )?;
    let guard = reply_dispatch_guard(
        &state.db, &original, &conversation, &bot, &attributed_api_key_id,
        reply_claims.as_ref(), adapter.persists_reply_attempt(),
    );
    let send = async {
    if let Ok(key) = crate::services::channel_supplemental_delivery::SAVED_RELAY_KEY.try_with(Clone::clone) {
        Box::pin(crate::services::channel_reply_delivery::send_saved_parts(&key,&state.db,&state.http_client,adapter,&bot,&original,&attributed_api_key_id,platform_conversation_id,&credentials,parts.unwrap_or_else(||vec![outbound.clone()]))).await.map(|(stored,outcome)| {stored_parts=Some(stored);outcome})
    } else if let Some(parts) = parts {
        Box::pin(crate::services::channel_reply_delivery::send_parts(
            &state.db,
            &state.http_client,
            adapter,
            &bot,
            &original,
            &attributed_api_key_id,
            platform_conversation_id,
            &credentials,
            parts,
        ))
        .await
        .map(|(stored, outcome)| {
            stored_parts = Some(stored);
            outcome
        })
    } else {
        if !crate::services::channel_adapters::meta::is_meta(&bot.platform) {
            crate::services::channel_platform::revalidate_post_effect().await?;
        }
        adapter
            .send_bound_reply_outcome(
                &state.db,
                &state.http_client,
                &bot,
                &original,
                &credentials,
                platform_conversation_id,
                &outbound,
                None,
            )
            .await
    }
    };
    let send_result = if let Some(guard) = guard {
        crate::services::channel_platform::with_post_effect_guard(guard, send).await
    } else {
        send.await
    };
    crate::services::channel_bot_service::record_outbound_outcome(
        &state.db,
        &bot.id,
        match &send_result {
            Ok(outcome) => outcome.error.as_ref(),
            Err(error) => Some(error),
        },
    )
    .await;
    let mut outcome = match send_result {
        Ok(outcome) => outcome,
        Err(error) => {
            if billing.is_some()
                && crate::services::channel_billing_service::blocks_channel(&error)
                && crate::services::channel_billing_service::suspend(
                    &crate::services::channel_inbound_service::InboundDeps::from(state),
                    &bot,
                    adapter,
                )
                .await
                .is_err()
            {
                tracing::warn!(bot_id = %bot.id, "X billing suspension cleanup will retry");
            }
            return Err(error);
        }
    };

    if let Some(observation) = &mut outcome.observation {
        observation.waba_id = bot.app_id.clone();
    }
    let platform_msg_id = outcome.final_id;
    let delivered_as = outcome
        .delivered_kinds
        .as_ref()
        .map(|kinds| kinds.iter().map(|kind| kind.as_str().to_owned()).collect());
    let kinds: Vec<_> = outcome
        .delivered_kinds
        .unwrap_or_else(|| outbound.attachments.iter().map(|a| a.kind).collect());
    // Store outbound-message metadata only (per ADR-013). The reply text
    // is already on the wire to the platform; we do not persist it.
    let stored = match stored_parts {
        Some(stored) => stored,
        None => {
            channel_relay_service::store_outbound_with_guest_turn(
                &state.db,
                &bot.id,
                &conversation.id,
                &bot.user_id,
                &bot.platform,
                &attributed_api_key_id,
                Some(&original.id),
                platform_msg_id.as_deref(),
                original.platform_conversation_id.as_deref(),
                kinds.first().map_or("text", |kind| kind.as_str()),
                outcome.observation,
                original.guest_relay.as_ref(),
            )
            .await?
        }
    };

    if let Some(error) = outcome.error {
        return Err(error);
    }

    if !outbound.attachments.is_empty() {
        audit_service::log_async(
            state.db.clone(),
            Some(bot.user_id.clone()),
            "channel_relay.reply.sent".into(),
            Some(
                serde_json::json!({"conversation_id": conversation.id, "platform": bot.platform,
                "bot_id": bot.id, "api_key_id": attributed_api_key_id, "attachment_kinds": kinds, "attachment_count": kinds.len()}),
            ),
            None,
            header_value(headers, "user-agent"),
            Some(attributed_api_key_id.clone()),
            None,
        );
    }

    // Telemetry: channel.reply_sent is sampled at 10% per
    // docs/TELEMETRY.md §6.5. Sampling key is the conversation hash (not
    // user id): hashing on user_id would make each bot owner either 100%
    // in or 100% out of the sample and skew the funnel toward whichever
    // agent is chattiest. Conversation-keyed sampling gives ~10% of
    // replies per conversation and averages to ~10% across users. Reply
    // mode is always "async" per ADR-013 (sync 200+body replies were
    // removed). Distinct_id on the emit is still the bot owner's user_id.
    //
    // `async_reply` uses `OptionalAuthUser` (reply tokens can authenticate
    // without a user session), so we get the API-key identity from the
    // resolved `attributed_api_key_id` rather than `auth_user.api_key_id`.
    // TelemetryContext is derived from request headers -- the middleware
    // extractor isn't in the signature.
    let distinct_id = bot.user_id.clone();
    let conversation_hash = hash_conversation_id(&conversation.platform_conversation_id);
    if should_sample_event("channel.reply_sent", &conversation_hash, 10) {
        let tele = TelemetryContext::from_request_headers(headers);
        emit_event(
            state.telemetry.as_deref(),
            &distinct_id,
            Some(attributed_api_key_id.as_str()),
            &tele,
            TelemetryEvent::ChannelReplySent {
                platform: bot.platform.clone(),
                reply_mode: "async".to_string(),
                // Hash: raw API-key UUID would be scrubbed to
                // `[UUID_REDACTED]`, losing the per-agent dimension this
                // field exists for. `hash_short_id` keeps per-agent
                // analytics possible without leaking the id.
                agent_api_key_id: Some(hash_short_id(&attributed_api_key_id)),
            },
        )
        .await;
    }

    Ok(Json(AsyncReplyResponse {
        message_id: stored.id,
        platform_message_id: platform_msg_id,
        delivered_as,
    }))

    }).await;
    if thread
        && failure_class.reason().is_some()
        && let Some(bot_id) = bot_id
        && let Err(error) = &result
        && !(requires_notice
            && failure_class == ReplyFailure::Target
            && crate::services::org_thread_notice::record_source_refusal(
                &state.db, &bot_id, &source,
            )
            .await)
    {
        crate::services::channel_thread_service::gateway::record_failure(
            &state.db,
            &bot_id,
            &owner,
            &source,
            failure_class,
            error,
        )
        .await;
    }
    result
}

#[cfg(test)]
pub(crate) async fn async_reply_with_test_adapter(
    state: &AppState,
    headers: &HeaderMap,
    body: AsyncReplyRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<Json<AsyncReplyResponse>> {
    let context = resolve_reply_request_context(state, headers, None, &body).await?;
    deliver_async_reply(state, headers, context, body, adapter).await
}

/// POST /api/v1/channel-relay/reply/update
///
/// Edit a previously-sent asynchronous reply by its upstream platform message
/// ID. The platform edit surface is adapter-specific; unsupported platforms
/// return `edit_unsupported`.
#[utoipa::path(
    post, path = "/api/v1/channel-relay/reply/update",
    operation_id = "channel_relay_update_reply",
    request_body = UpdateReplyRequest,
    responses((status = 200, body = UpdateReplyResponse)),
    tag = "Channel relay"
)]
pub async fn update_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    OptionalAuthUser(auth_user): OptionalAuthUser,
    Json(body): Json<UpdateReplyRequest>,
) -> AppResult<Json<UpdateReplyResponse>> {
    if !body.reply.attachments.is_empty() {
        return Err(AppError::ValidationError(
            "Reply updates do not accept attachments".into(),
        ));
    }
    let context = resolve_edit_request_context(&state, &headers, auth_user.as_ref(), &body).await?;
    // Keyed on the resolved row: platform message IDs repeat across chats and
    // tenants, so keying on them would let unrelated edits drain each other.
    check_message_edit_rate_limit(&state, &context.outbound.id).await?;
    if is_device_reply_forbidden(&context.outbound.platform, &context.conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }
    #[cfg(test)]
    let override_adapter = TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .get(&context.bot.id)
        .cloned();
    #[cfg(test)]
    if let Some(adapter) = override_adapter {
        return edit_resolved_reply(&state, &headers, context, body, adapter.as_ref()).await;
    }
    let adapter = resolve_adapter(&context.bot.platform, &state.token_exchange_cache)?;
    edit_resolved_reply(&state, &headers, context, body, adapter.as_ref()).await
}

/// Pre-0.21.0 outbound rows lack the platform address; recover it from their
/// inbound anchor, then from a concrete route when that anchor is unavailable.
fn resolve_edit_conversation_id<'a>(
    outbound: Option<&'a str>,
    inbound: Option<&'a str>,
    conversation: &'a str,
) -> AppResult<&'a str> {
    [outbound, inbound, Some(conversation)]
        .into_iter()
        .flatten()
        .find(|id| is_concrete_platform_address(id))
        .ok_or(AppError::ChannelConversationNotAddressable)
}

async fn edit_resolved_reply(
    state: &AppState,
    headers: &HeaderMap,
    context: EditRequestContext,
    body: UpdateReplyRequest,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<Json<UpdateReplyResponse>> {
    let EditRequestContext {
        outbound,
        conversation,
        bot,
        attributed_api_key_id,
        row_pinned,
    } = context;
    if !body.reply.attachments.is_empty() {
        return Err(AppError::ValidationError(
            "Reply updates do not accept attachments".into(),
        ));
    }
    // Even a unique match may belong to another chat when the intended row
    // expired or was never stored, so these platforms need the exact row.
    if !row_pinned && adapter.message_ids_are_chat_scoped() {
        return Err(AppError::ValidationError(format!(
            "outbound_message_id is required to edit {} messages: their message IDs repeat \
             across chats. Pass the message_id returned by /reply or /send.",
            bot.platform
        )));
    }
    validate_reply_for_adapter(&body.reply, adapter)?;
    let inbound = if !outbound
        .platform_conversation_id
        .as_deref()
        .is_some_and(is_concrete_platform_address)
        && let Some(inbound_id) = outbound.reply_to_message_id.as_deref()
    {
        match channel_relay_service::get_message(&state.db, inbound_id).await {
            Ok(message) => Some(message),
            Err(AppError::NotFound(_)) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let platform_conversation_id = resolve_edit_conversation_id(
        outbound.platform_conversation_id.as_deref(),
        inbound
            .as_ref()
            .and_then(|row| row.platform_conversation_id.as_deref()),
        &conversation.platform_conversation_id,
    )?;
    let bot_token = crate::services::channel_credentials::resolve_bot_token(
        &state.db,
        &state.encryption_keys,
        adapter,
        &bot,
    )
    .await?;
    let platform_secrets = if bot.credential_source == "platform" {
        Some(
            crate::services::channel_managed::build_verify_secrets(
                &state.db,
                &state.encryption_keys,
                adapter,
                &bot,
            )
            .await?,
        )
    } else {
        None
    };
    let edit = if channel_reply_plan::uses_relay_renderer(
        adapter.platform_id(),
        body.reply.metadata.as_ref(),
    ) {
        let part = channel_reply_plan::single_text_part(
            &OutboundReply {
                text: body.reply.text,
                metadata: body.reply.metadata,
                attachments: vec![],
                reply_to_platform_message_id: None,
            },
            adapter.platform_id(),
        )?;
        OutboundEdit {
            text: part.text,
            metadata: part.metadata,
        }
    } else {
        OutboundEdit {
            text: body.reply.text,
            metadata: body.reply.metadata,
        }
    };

    crate::services::ownership_transfer_service::require_current_bot(&state.db, &bot).await?;
    guest_relay::revalidate_edit(
        &state.db,
        &outbound,
        &conversation,
        &bot,
        &attributed_api_key_id,
        platform_conversation_id,
        edit.metadata.is_some(),
    )
    .await?;
    let edit_result = crate::services::telegram_formatting::scope(
        &state.db,
        crate::services::telegram_formatting::Receipt {
            collection: crate::models::channel_message::COLLECTION_NAME,
            filter: doc! {"_id": &outbound.id, "channel_bot_id": &bot.id},
            field: "formatting_fallback".into(),
            plain: false,
        },
        Some(&bot.id),
        adapter.edit_reply(
            &state.http_client,
            &crate::services::channel_platform::BotCredentials {
                billing: None,
                token: &bot_token,
                platform_bot_id: Some(&bot.platform_bot_id),
                platform_secrets: platform_secrets.as_ref(),
            },
            platform_conversation_id,
            &body.message_id,
            &edit,
        ),
    )
    .await;
    crate::services::channel_bot_service::record_outbound_outcome(
        &state.db,
        &bot.id,
        edit_result.as_ref().err(),
    )
    .await;
    edit_result?;

    let edited_at = Utc::now();

    channel_relay_service::update_outbound_message_timestamp(&state.db, &outbound.id, edited_at)
        .await?;

    audit_service::log_async(
        state.db.clone(),
        Some(bot.user_id.clone()),
        "channel_relay.reply.edit".to_string(),
        Some(serde_json::json!({
            "outbound_message_id": outbound.id,
            "inbound_message_id": outbound.reply_to_message_id,
            "conversation_id": conversation.id,
            "api_key_id": attributed_api_key_id.clone(),
            "bot_id": bot.id,
            "platform": outbound.platform,
            "platform_message_id": body.message_id,
        })),
        None,
        header_value(headers, "user-agent"),
        Some(attributed_api_key_id),
        None,
    );

    Ok(Json(UpdateReplyResponse {
        upstream_message_id: body.message_id,
        edited_at: edited_at.to_rfc3339(),
    }))
}

/// Authenticated, read-only media access. Reading never consumes a reply-token JTI.
#[utoipa::path(
    get, path = "/api/v1/channel-relay/messages/{message_id}/attachments/{index}",
    operation_id = "channel_relay_attachment",
    params(("message_id" = String, Path), ("index" = usize, Path)),
    responses((status = 200, description = "Raw attachment with its response Content-Type", content_type = "*/*", body = Vec<u8>)),
    tag = "Channel relay"
)]
pub async fn fetch_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    OptionalAuthUser(auth_user): OptionalAuthUser,
    Path((message_id, index)): Path<(String, usize)>,
) -> AppResult<axum::response::Response> {
    let context = if let Some(token) = extract_bearer_token(&headers)?
        && token_targets_reply_audience(&token)
    {
        resolve_reply_token_message_context(&state, &token, &message_id, false).await?
    } else {
        let auth = auth_user.as_ref().ok_or_else(|| {
            AppError::Unauthorized("Agent API key or reply token required".into())
        })?;
        crate::mw::rate_limit::check_agent_rate_limit(&state.per_agent_limiter, auth).await?;
        let body = AsyncReplyRequest {
            thread_reply: false,
            message_id,
            reply: AsyncReplyBody {
                text: None,
                metadata: None,
                attachments: vec![],
            },
        };
        resolve_api_key_reply_context(&state, auth, &body).await?
    };
    if is_device_reply_forbidden(&context.original.platform, &context.conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }
    if context.original.guest_relay.is_some() {
        return Err(AppError::Forbidden(
            "Guest relay capabilities authorize replies only".into(),
        ));
    }
    let adapter = resolve_adapter(&context.conversation.platform, &state.token_exchange_cache)?;
    fetch_resolved_attachment(&state, context, index, adapter.as_ref()).await
}

async fn fetch_resolved_attachment(
    state: &AppState,
    context: ReplyRequestContext,
    index: usize,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<axum::response::Response> {
    if is_device_reply_forbidden(&context.original.platform, &context.conversation.platform) {
        return Err(AppError::DeviceChannelReplyNotAllowed);
    }
    let bot = match context.validated_bot {
        Some(bot) => bot,
        None => load_active_bot(state, &context.original).await?,
    };
    validate_message_bot_scope(&context.original, &context.conversation, &bot)?;
    if context.original.direction != "inbound" {
        return Err(AppError::ChannelAttachmentNotFound);
    }
    let attachment =
        crate::services::channel_media_fetch::selector(&context.original, index, false)?;
    let fetched = crate::services::channel_media_fetch::fetch(
        &state.db,
        &state.encryption_keys,
        &state.http_client,
        &bot,
        &attachment,
        adapter,
        state.config.channel_media_max_bytes,
    )
    .await?;
    tracing::debug!(message_id = %context.original.id, index, byte_count = fetched.bytes.len(), "Channel attachment fetched");
    let lark = matches!(bot.platform.as_str(), "lark" | "feishu");
    let image_type = (lark && attachment.content_type == "image")
        .then(|| crate::services::attachment_filename::image_content_type(&fetched.bytes))
        .flatten();
    let content_type = image_type
        .or(fetched.mime_type.as_deref())
        .and_then(|value| axum::http::HeaderValue::from_str(value).ok())
        .unwrap_or_else(|| axum::http::HeaderValue::from_static("application/octet-stream"));
    let length = fetched.bytes.len();
    let name = if lark {
        fetched.filename.clone().unwrap_or_else(|| {
            crate::services::attachment_filename::default_name(
                None,
                image_type.unwrap_or("application/octet-stream"),
                crate::services::assistant_upload_service::MAX_FILENAME_CHARS,
            )
        })
    } else {
        fetched
            .filename
            .clone()
            .unwrap_or_else(|| "attachment".into())
    };
    let ascii_name = channel_media_service::safe_filename(Some(&name));
    let mut disposition = format!("attachment; filename=\"{}\"", ascii_name);
    if lark && ascii_name != name {
        disposition.push_str(&format!(
            "; filename*=UTF-8''{}",
            urlencoding::encode(&name)
        ));
    }
    let mut response = axum::response::Response::new(axum::body::Body::from(fetched.bytes));
    let headers = response.headers_mut();
    headers.insert(axum::http::header::CONTENT_TYPE, content_type);
    headers.insert(axum::http::header::CONTENT_LENGTH, length.into());
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_str(&disposition)
            .map_err(|_| channel_media_service::fetch_failed())?,
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}

/// GET /api/v1/channel-relay/messages/{conversation_id}
///
/// List messages for a conversation. The calling agent must be the assigned
/// agent for the conversation.
pub async fn list_messages(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(conversation_id): Path<String>,
    Query(params): Query<ListMessagesQuery>,
) -> AppResult<Json<MessageListResponse>> {
    let caller_api_key_id = auth_user.api_key_id.as_deref().ok_or_else(|| {
        AppError::Forbidden("This endpoint requires API key authentication".to_string())
    })?;

    // Verify the conversation exists and the API key has access
    let conversation = state
        .db
        .collection::<ChannelConversation>(CONVERSATIONS)
        .find_one(doc! { "_id": &conversation_id })
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Conversation not found: {conversation_id}")))?;

    if conversation.agent_api_key_id != caller_api_key_id
        || conversation.user_id != auth_user.user_id.to_string()
    {
        return Err(AppError::Forbidden(
            "API key is not the assigned agent for this conversation".to_string(),
        ));
    }

    let per_page = params.per_page.clamp(1, 100);
    let (messages, total) = channel_relay_service::list_messages(
        &state.db,
        &conversation_id,
        &conversation.user_id,
        params.page,
        per_page,
    )
    .await?;

    let mut delivery = crate::services::channel_delivery_service::summaries(
        &state.db,
        &messages,
        &conversation.user_id,
        conversation.platform_conversation_type == "private",
    )
    .await?;
    let items = messages
        .iter()
        .map(|msg| {
            let mut item = message_to_item(msg, &state.config.base_url);
            item.delivery = delivery.remove(&msg.id).map(DeliveryItem::from);
            item
        })
        .collect();

    Ok(Json(MessageListResponse {
        messages: items,
        total,
        page: params.page,
        per_page,
    }))
}

/// GET /api/v1/channel-relay/resolve-sender
///
/// Resolve a platform sender to a NyxID user by checking the
/// `notification_channels` collection for matching `telegram_chat_id`.
pub async fn resolve_sender(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(params): Query<ResolveSenderQuery>,
) -> AppResult<Json<ResolveSenderResponse>> {
    if params.platform.is_empty() || params.platform_id.is_empty() {
        return Err(AppError::ValidationError(
            "platform and platform_id are required".to_string(),
        ));
    }

    // Require API-key authentication and scope lookups to the bot owner's
    // account. This prevents cross-tenant probing of notification metadata.
    let _api_key_id = auth_user.api_key_id.as_deref().ok_or_else(|| {
        AppError::Forbidden("This endpoint requires API key authentication".to_string())
    })?;
    let owner_user_id = auth_user.user_id.to_string();

    // Currently only Telegram is supported for sender resolution
    let (nyxid_user_id, linked) = match params.platform.as_str() {
        "telegram" | "telegram-new" => {
            // Parse the platform_id as an i64 chat ID
            let chat_id: i64 = params.platform_id.parse().map_err(|_| {
                AppError::ValidationError(
                    "platform_id must be a numeric Telegram chat ID".to_string(),
                )
            })?;

            // Scoped to the bot owner's account only
            let channel = state
                .db
                .collection::<NotificationChannel>(NOTIFICATION_CHANNELS)
                .find_one(doc! {
                    "user_id": &owner_user_id,
                    "telegram_chat_id": chat_id,
                })
                .await?;

            match channel {
                Some(nc) => (Some(nc.user_id), true),
                None => (None, false),
            }
        }
        _ => (None, false),
    };

    Ok(Json(ResolveSenderResponse {
        platform: params.platform,
        platform_id: params.platform_id,
        nyxid_user_id,
        linked,
    }))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::credential_record_fixtures::BotSecret;
    use futures::TryStreamExt;
    use jsonwebtoken::{Algorithm, Header, encode};
    use mongodb::bson::doc;
    use uuid::Uuid;

    use crate::test_utils::{connect_test_database, test_app_state};

    mod complete_replies {
        use super::*;
        include!("channel_relay_complete_tests.rs");
    }

    mod attachment_downloads {
        use super::*;
        include!("channel_relay_attachment_tests.rs");
    }

    struct ReplyTokenFixture {
        state: AppState,
        api_key: ApiKey,
        bot: ChannelBot,
        conversation: ChannelConversation,
        message: ChannelMessage,
        outbound_message: ChannelMessage,
    }

    #[derive(Default)]
    struct RecordingSendAdapter {
        whatsapp_base: Option<String>,
        telegram_base: Option<String>,
        calls: std::sync::atomic::AtomicUsize,
        media: bool,
        recorded_media: std::sync::Mutex<Vec<bytes::Bytes>>,
        fail: std::sync::atomic::AtomicBool,
        billing_error: bool,
        persists_attempt: bool,
        /// Select the native edit contract to record when enabled.
        edit_platform: Option<&'static str>,
        edit_calls: std::sync::Mutex<Vec<(String, String)>>,
    }

    #[async_trait::async_trait]
    impl crate::services::channel_platform::PlatformAdapter for RecordingSendAdapter {
        fn persists_reply_attempt(&self) -> bool {
            self.persists_attempt
        }
        fn message_ids_are_chat_scoped(&self) -> bool {
            matches!(self.edit_platform, Some("telegram" | "telegram-new"))
        }
        fn media_capabilities(&self) -> crate::services::channel_platform::MediaCapabilities {
            if self.media {
                crate::services::channel_platform::MediaCapabilities::ALL
            } else {
                crate::services::channel_platform::MediaCapabilities::NONE
            }
        }
        async fn fetch_attachment(
            &self,
            _http: &reqwest::Client,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
            _attachment: &crate::services::channel_platform::InboundAttachment,
            _max_bytes: u64,
        ) -> AppResult<crate::services::channel_platform::FetchedMedia> {
            assert_eq!(credentials.token, "bot-token");
            Ok(crate::services::channel_platform::FetchedMedia {
                bytes: bytes::Bytes::from_static(b"private document"),
                mime_type: Some("application/pdf".into()),
                filename: Some("unsafe\"\r\n.pdf".into()),
            })
        }
        fn platform_id(&self) -> &str {
            self.edit_platform.unwrap_or("telegram")
        }
        fn platform_credentials(
            &self,
        ) -> Option<crate::services::channel_managed::PlatformCredentialDescriptor> {
            (self.edit_platform == Some("telegram-new"))
                .then(crate::services::channel_adapters::telegram_new::credential_descriptor)
        }
        fn outbound_capabilities(&self) -> crate::services::channel_platform::OutboundCapabilities {
            crate::services::channel_platform::OutboundCapabilities {
                initiated_send: true,
                reply_to: self.edit_platform.is_none(),
                thread: self.edit_platform.is_none(),
                edit: self.edit_platform.is_some(),
            }
        }
        async fn edit_reply(
            &self,
            _http: &reqwest::Client,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
            conversation_id: &str,
            message_id: &str,
            edit: &OutboundEdit,
        ) -> AppResult<()> {
            if self.edit_platform.is_none() {
                return Err(AppError::ChannelPlatformEditUnsupported);
            }
            assert_eq!(credentials.token, "bot-token");
            assert_eq!(credentials.platform_bot_id, Some("bot_123"));
            assert_eq!(
                credentials.platform_secrets.is_some(),
                self.edit_platform == Some("telegram-new")
            );
            self.edit_calls
                .lock()
                .unwrap()
                .push((conversation_id.into(), message_id.into()));
            assert_eq!(edit.text.as_deref(), Some("Updated digest"));
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        async fn send_bound_reply_outcome(
            &self,
            db: &mongodb::Database,
            http: &reqwest::Client,
            bot: &ChannelBot,
            original: &ChannelMessage,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
            target: &str,
            reply: &OutboundReply,
            thread_target: Option<&crate::services::channel_thread_service::ThreadReplyTarget>,
        ) -> AppResult<crate::services::channel_platform::SendOutcome> {
            assert!(thread_target.is_none());
            if self.whatsapp_base.is_some() || self.telegram_base.is_some() {
                self.send_reply_outcome(http, credentials, target, reply)
                    .await
            } else {
                self.send_bound_reply(db, http, bot, original, credentials, target, reply)
                    .await
                    .map(crate::services::channel_platform::SendOutcome::legacy)
            }
        }
        async fn send_reply_outcome(
            &self,
            http: &reqwest::Client,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
            target: &str,
            reply: &OutboundReply,
        ) -> AppResult<crate::services::channel_platform::SendOutcome> {
            if let Some(base) = &self.telegram_base {
                crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(
                    base,
                )
                .send_reply_outcome(http, credentials, target, reply)
                .await
            } else if let Some(base) = &self.whatsapp_base {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                crate::services::channel_adapters::whatsapp::send_outcome_at(
                    http,
                    credentials,
                    target,
                    reply,
                    base,
                )
                .await
            } else {
                self.send_reply(http, credentials, target, reply)
                    .await
                    .map(crate::services::channel_platform::SendOutcome::legacy)
            }
        }
        async fn send_reply(
            &self,
            _http: &reqwest::Client,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
            target: &str,
            reply: &OutboundReply,
        ) -> AppResult<Option<String>> {
            assert_eq!(target, "chat_123");
            assert_eq!(credentials.token, "bot-token");
            if !self.media {
                assert!(reply.reply_to_platform_message_id.is_none());
            }
            self.recorded_media
                .lock()
                .unwrap()
                .extend(reply.attachments.iter().map(|a| a.bytes.clone()));
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.billing_error {
                return Err(AppError::InsufficientCredits);
            }
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AppError::ChannelPlatformError(
                    "Simulated upstream failure".into(),
                ));
            }
            Ok(Some("accepted-123".to_string()))
        }
        async fn verify_webhook(
            &self,
            _bot: &ChannelBot,
            _secrets: Option<&crate::services::channel_platform::PlatformVerifySecrets>,
            _headers: &HeaderMap,
            _body: &[u8],
        ) -> AppResult<()> {
            unreachable!()
        }
        async fn parse_inbound(
            &self,
            _body: &[u8],
        ) -> AppResult<Vec<crate::services::channel_platform::InboundMessage>> {
            unreachable!()
        }
        async fn register_webhook(
            &self,
            _http: &reqwest::Client,
            _token: &str,
            _url: &str,
            _secret: &str,
        ) -> AppResult<()> {
            unreachable!()
        }
        async fn verify_bot_token(
            &self,
            _http: &reqwest::Client,
            _credentials: &crate::services::channel_platform::BotCredentials<'_>,
        ) -> AppResult<crate::services::channel_platform::BotIdentity> {
            unreachable!()
        }
    }

    fn send_body(fixture: &ReplyTokenFixture, key: Option<&str>) -> SendMessageRequest {
        SendMessageRequest {
            conversation_id: fixture.conversation.id.clone(),
            message: body(Some("private test text"), None),
            idempotency_key: key.map(String::from),
        }
    }

    async fn enable_initiated(fixture: &mut ReplyTokenFixture) {
        fixture.conversation.allow_agent_initiated = true;
        fixture
            .state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .replace_one(
                doc! { "_id": &fixture.conversation.id },
                &fixture.conversation,
            )
            .await
            .unwrap();
        fixture.state.per_conversation_initiate_limiter = std::sync::Arc::new(
            crate::mw::rate_limit::PerChannelEventLimiter::new(1000, 1000),
        );
    }

    async fn send_with_adapter(
        fixture: &ReplyTokenFixture,
        auth: &AuthUser,
        body: SendMessageRequest,
        adapter: &dyn crate::services::channel_platform::PlatformAdapter,
    ) -> AppResult<AsyncReplyResponse> {
        check_initiate_rate_limit(&fixture.state, &body.conversation_id).await?;
        let (conversation, bot, _) =
            resolve_initiated_context(&fixture.state, auth, &body.conversation_id).await?;
        deliver_initiated_message(
            &fixture.state,
            &HeaderMap::from_iter([(
                axum::http::header::USER_AGENT,
                axum::http::HeaderValue::from_static("nyxid-channel-test"),
            )]),
            auth,
            &conversation,
            &bot,
            body,
            adapter,
        )
        .await
    }

    #[tokio::test]
    async fn channel_initiated_send_persists_only_metadata_and_replays_receipt() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_receipt").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        enable_initiated(&mut fixture).await;
        let adapter = RecordingSendAdapter::default();
        let auth = api_key_auth_user(&fixture.api_key);
        let audit_written = audit_service::notify_on_audit_write_for_user(
            "channel_message_initiated",
            &fixture.api_key.user_id,
        );
        let first = send_with_adapter(&fixture, &auth, send_body(&fixture, Some("same")), &adapter)
            .await
            .unwrap();
        let second =
            send_with_adapter(&fixture, &auth, send_body(&fixture, Some("same")), &adapter)
                .await
                .unwrap();
        crate::api_docs::contract_tests::check_json(
            "/api/v1/channel-relay/send",
            "post",
            "200",
            &serde_json::to_value(&first).unwrap(),
        );
        assert_eq!(first.message_id, second.message_id);
        assert_eq!(first.platform_message_id, second.platform_message_id);
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let audit_id = tokio::time::timeout(std::time::Duration::from_secs(5), audit_written)
            .await
            .unwrap()
            .unwrap();
        let audit = fixture
            .state
            .db
            .collection::<crate::models::audit_log::AuditLog>(
                crate::models::audit_log::COLLECTION_NAME,
            )
            .find_one(doc! { "_id": audit_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(audit.user_agent.as_deref(), Some("nyxid-channel-test"));
        let row = channel_relay_service::get_message(&fixture.state.db, &first.message_id)
            .await
            .unwrap();
        assert_eq!(row.reply_to_message_id, None);
        assert_eq!(row.platform_conversation_id.as_deref(), Some("chat_123"));
        assert_eq!(row.direction, "outbound");
        let raw = fixture
            .state
            .db
            .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
            .find_one(doc! { "_id": &first.message_id })
            .await
            .unwrap()
            .unwrap();
        assert!(raw.get_array("attachments").unwrap().is_empty());
        for field in ["text", "raw_platform_data", "metadata"] {
            assert!(!raw.contains_key(field));
        }
        let claim = fixture
            .state
            .db
            .collection::<bson::Document>(crate::models::channel_send_claim::COLLECTION_NAME)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.get_str("status").unwrap(), "sent");
        assert!(claim.get_datetime("expires_at").is_ok());
        assert!(!claim.to_string().contains("private test text"));
        let mut changed = send_body(&fixture, Some("same"));
        changed.message.text = Some("different".into());
        assert!(matches!(
            send_with_adapter(&fixture, &auth, changed, &adapter).await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_agent_message_page_enriches_only_authorized_owner_rows() {
        let fixture = setup_reply_token_fixture("channel_wa_receipt_page")
            .await
            .unwrap();
        let db = &fixture.state.db;
        crate::services::channel_delivery_service::ensure_indexes(db)
            .await
            .unwrap();
        let mut bot = fixture.bot.clone();
        bot.platform = "whatsapp".into();
        bot.platform_bot_id = "123".into();
        let row = channel_relay_service::store_outbound_message(
            db,
            &bot.id,
            &fixture.conversation.id,
            &bot.user_id,
            "whatsapp",
            &fixture.api_key.id,
            None,
            Some("wamid.page"),
            Some("789"),
            "text",
            Some(crate::models::channel_delivery::PlatformSendRecord {
                phone_number_id: "123".into(),
                waba_id: bot.app_id.clone(),
                recipient_id: "789".into(),
                component_ids: vec!["wamid.page".into()],
                expected_components: 1,
                complete: true,
                uncertain: false,
                failure_code: None,
            }),
        )
        .await
        .unwrap();
        crate::services::channel_delivery_service::observe(
            db,
            &bot,
            &[
                crate::services::channel_delivery_service::ReceiptObservation {
                    message_id: "wamid.page".into(),
                    recipient_id: "789".into(),
                    status: crate::services::channel_delivery_service::ReceiptStatus::Read,
                    provider_at: Utc::now(),
                    error_codes: vec![],
                },
            ],
        )
        .await
        .unwrap();
        let auth = api_key_auth_user(&fixture.api_key);
        let response = list_messages(
            State(fixture.state.clone()),
            auth.clone(),
            Path(fixture.conversation.id.clone()),
            Query(ListMessagesQuery {
                page: 1,
                per_page: 50,
            }),
        )
        .await
        .unwrap()
        .0;
        let item = response
            .messages
            .iter()
            .find(|message| message.id == row.id)
            .unwrap();
        assert_eq!(item.delivery.as_ref().unwrap().status, "read");
        let json = serde_json::to_value(item).unwrap();
        assert!(json["delivery"]["components"][0]["read_at"].is_string());
        assert!(json["delivery"].get("recipient_id").is_none());
        assert!(json.get("platform_send").is_none());
        let mut wrong = auth.clone();
        wrong.user_id = Uuid::new_v4();
        assert!(matches!(
            list_messages(
                State(fixture.state.clone()),
                wrong,
                Path(fixture.conversation.id.clone()),
                Query(ListMessagesQuery {
                    page: 1,
                    per_page: 50
                })
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        let mut wrong_key = auth;
        wrong_key.api_key_id = Some(Uuid::new_v4().to_string());
        assert!(matches!(
            list_messages(
                State(fixture.state.clone()),
                wrong_key,
                Path(fixture.conversation.id.clone()),
                Query(ListMessagesQuery {
                    page: 1,
                    per_page: 50
                })
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_whatsapp_bound_partial_reply_persists_all_accepted_evidence() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let mut fixture = setup_reply_token_fixture("channel_wa_partial_reply")
            .await
            .unwrap();
        fixture.bot.platform = "whatsapp".into();
        fixture.bot.platform_bot_id = "123".into();
        fixture.bot.app_id = Some("456".into());
        fixture.conversation.platform = "whatsapp".into();
        fixture.conversation.platform_conversation_id = "789".into();
        fixture.message.platform = "whatsapp".into();
        fixture.message.platform_conversation_id = Some("789".into());
        let server = MockServer::start().await;
        let counter = std::sync::atomic::AtomicUsize::new(0);
        Mock::given(method("POST"))
            .and(path("/123/messages"))
            .respond_with(move |_: &wiremock::Request| {
                if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"messages":[{"id":"wamid.accepted"}]}))
                } else {
                    ResponseTemplate::new(503)
                }
            })
            .expect(2)
            .mount(&server)
            .await;
        let adapter = RecordingSendAdapter {
            whatsapp_base: Some(server.uri()),
            ..Default::default()
        };
        let context = ReplyRequestContext {
            original: fixture.message.clone(),
            conversation: fixture.conversation.clone(),
            attributed_api_key_id: fixture.api_key.id.clone(),
            validated_bot: Some(fixture.bot.clone()),
            reply_claims: None,
        };
        let request = AsyncReplyRequest {
            thread_reply: false,
            message_id: fixture.message.id.clone(),
            reply: body(Some(&"t".repeat(4097)), None),
        };
        assert!(
            deliver_async_reply(
                &fixture.state,
                &HeaderMap::new(),
                context,
                request,
                &adapter
            )
            .await
            .is_err()
        );
        let stored = fixture
            .state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .find_one(doc! {"platform":"whatsapp", "direction":"outbound"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.reply_to_message_id.as_deref(),
            Some(fixture.message.id.as_str())
        );
        assert_eq!(
            stored.platform_message_id.as_deref(),
            Some("wamid.accepted")
        );
        let record = stored.platform_send.unwrap();
        assert_eq!(record.component_ids, vec!["wamid.accepted"]);
        // Each row now describes one platform part; the logical receipt owns completion.
        assert!(record.complete);
        assert!(!record.uncertain);
        let logical = fixture
            .state
            .db
            .collection::<bson::Document>(crate::models::channel_reply_delivery::COLLECTION_NAME)
            .find_one(doc! {"inbound_message_id": &fixture.message.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!logical.get_bool("complete").unwrap());
        let parts = logical.get_array("parts").unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0].as_document().unwrap().get_str("status").unwrap(),
            "accepted"
        );
        assert_eq!(
            parts[1].as_document().unwrap().get_str("status").unwrap(),
            "uncertain"
        );
        assert_eq!(record.waba_id.as_deref(), Some("456"));
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_whatsapp_initiated_claims_follow_real_provider_certainty() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        for mode in ["refused", "unknown", "partial", "complete"] {
            let mut fixture = setup_reply_token_fixture("channel_wa_send_certainty")
                .await
                .unwrap();
            enable_initiated(&mut fixture).await;
            fixture.bot.platform = "whatsapp".into();
            fixture.bot.platform_bot_id = "123".into();
            fixture.bot.app_id = Some("456".into());
            fixture.conversation.platform = "whatsapp".into();
            fixture.conversation.platform_conversation_id = "789".into();
            fixture
                .state
                .db
                .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
                .replace_one(doc! {"_id":&fixture.bot.id}, &fixture.bot)
                .await
                .unwrap();
            fixture
                .state
                .db
                .collection::<ChannelConversation>(CONVERSATIONS)
                .replace_one(doc! {"_id":&fixture.conversation.id}, &fixture.conversation)
                .await
                .unwrap();
            let server = MockServer::start().await;
            let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = counter.clone();
            Mock::given(method("POST"))
                .and(path("/123/messages"))
                .respond_with(move |_: &wiremock::Request| {
                    let attempt = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if mode == "refused" || (mode == "partial" && attempt == 1) {
                        ResponseTemplate::new(400).set_body_json(
                            serde_json::json!({"error":{"code":190,"message":"private"}}),
                        )
                    } else if mode == "unknown" {
                        ResponseTemplate::new(503).set_body_string("upstream unavailable")
                    } else {
                        ResponseTemplate::new(200).set_body_json(
                            serde_json::json!({"messages":[{"id":format!("wamid.{attempt}")}]}),
                        )
                    }
                })
                .mount(&server)
                .await;
            let adapter = RecordingSendAdapter {
                whatsapp_base: Some(server.uri()),
                ..Default::default()
            };
            let auth = api_key_auth_user(&fixture.api_key);
            let request = || {
                let mut request = send_body(&fixture, Some("stable-key"));
                request.message.text = Some("t".repeat(4097));
                request
            };
            let first = send_with_adapter(&fixture, &auth, request(), &adapter).await;
            assert_eq!(first.is_ok(), mode == "complete");
            let second = send_with_adapter(&fixture, &auth, request(), &adapter).await;
            let rows = fixture
                .state
                .db
                .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
                .find(doc! {"platform":"whatsapp", "direction":"outbound"})
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
            if mode == "refused" {
                assert!(matches!(second, Err(AppError::ChannelPlatformError(_))));
                assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
                assert!(rows.is_empty());
                assert_eq!(
                    fixture
                        .state
                        .db
                        .collection::<bson::Document>(
                            crate::models::channel_send_claim::COLLECTION_NAME
                        )
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    0
                );
            } else {
                assert_eq!(rows.len(), 1);
                let record = rows[0].platform_send.as_ref().unwrap();
                assert_eq!(record.waba_id.as_deref(), Some("456"));
                assert_eq!(record.phone_number_id, "123");
                assert_eq!(record.recipient_id, "789");
                assert_eq!(record.complete, mode == "complete");
                assert_eq!(record.uncertain, mode == "unknown");
                assert_eq!(
                    record.component_ids.len(),
                    match mode {
                        "complete" => 2,
                        "partial" => 1,
                        _ => 0,
                    }
                );
                assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
                if mode == "complete" {
                    assert_eq!(first.unwrap().message_id, second.unwrap().message_id);
                } else {
                    assert!(matches!(second, Err(AppError::Conflict(_))));
                }
            }
            fixture.state.db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn channel_initiated_failure_releases_claim_and_pending_conflicts() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_retry").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        enable_initiated(&mut fixture).await;
        let auth = api_key_auth_user(&fixture.api_key);
        let adapter = RecordingSendAdapter::default();
        adapter
            .fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(
            send_with_adapter(
                &fixture,
                &auth,
                send_body(&fixture, Some("retry")),
                &adapter
            )
            .await,
            Err(AppError::ChannelPlatformError(_))
        ));
        assert_eq!(
            fixture
                .state
                .db
                .collection::<bson::Document>(crate::models::channel_send_claim::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        adapter
            .fail
            .store(false, std::sync::atomic::Ordering::SeqCst);
        send_with_adapter(
            &fixture,
            &auth,
            send_body(&fixture, Some("retry")),
            &adapter,
        )
        .await
        .unwrap();
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        let fingerprint =
            channel_send_service::delivery_fingerprint(Some("private test text"), None, &[], 1024)
                .unwrap();
        let (a, b) = tokio::join!(
            channel_send_service::claim_send(
                &fixture.state.db,
                &fixture.conversation.id,
                "pending",
                &fingerprint
            ),
            channel_send_service::claim_send(
                &fixture.state.db,
                &fixture.conversation.id,
                "pending",
                &fingerprint
            ),
        );
        assert!(matches!(
            (&a, &b),
            (
                Ok(channel_send_service::ClaimResult::Claimed(_)),
                Err(AppError::Conflict(_))
            ) | (
                Err(AppError::Conflict(_)),
                Ok(channel_send_service::ClaimResult::Claimed(_))
            )
        ));
        assert!(matches!(
            send_with_adapter(
                &fixture,
                &auth,
                send_body(&fixture, Some("pending")),
                &adapter
            )
            .await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_initiated_gates_auth_opt_in_device_address_and_liveness() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_gates").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        let auth = api_key_auth_user(&fixture.api_key);
        let adapter = RecordingSendAdapter::default();
        assert!(matches!(
            send_with_adapter(&fixture, &auth, send_body(&fixture, None), &adapter).await,
            Err(AppError::ChannelAgentInitiateNotAllowed)
        ));
        enable_initiated(&mut fixture).await;
        for method in [
            AuthMethod::Relay,
            AuthMethod::Delegated,
            AuthMethod::ServiceAccount,
        ] {
            let mut denied = auth.clone();
            denied.auth_method = method;
            assert!(
                resolve_initiated_context(&fixture.state, &denied, "missing")
                    .await
                    .is_err_and(|error| error.is_forbidden())
            );
        }
        let mut wrong = auth.clone();
        wrong.api_key_id = Some(Uuid::new_v4().to_string());
        assert!(matches!(
            resolve_initiated_context(&fixture.state, &wrong, &fixture.conversation.id).await,
            Err(AppError::Forbidden(_))
        ));
        for platform_id in ["*", ""] {
            fixture
                .state
                .db
                .collection::<ChannelConversation>(CONVERSATIONS)
                .update_one(
                    doc! { "_id": &fixture.conversation.id },
                    doc! { "$set": { "platform_conversation_id": platform_id } },
                )
                .await
                .unwrap();
            assert!(matches!(
                resolve_initiated_context(&fixture.state, &auth, &fixture.conversation.id).await,
                Err(AppError::ChannelConversationNotAddressable)
            ));
        }
        fixture
            .state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": { "platform": "device", "channel_bot_id": bson::Bson::Null } },
            )
            .await
            .unwrap();
        assert!(matches!(
            resolve_initiated_context(&fixture.state, &auth, &fixture.conversation.id).await,
            Err(AppError::DeviceChannelReplyNotAllowed)
        ));
        fixture
            .state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .replace_one(
                doc! { "_id": &fixture.conversation.id },
                &fixture.conversation,
            )
            .await
            .unwrap();
        fixture
            .state
            .db
            .collection::<ApiKey>(API_KEYS)
            .update_one(
                doc! { "_id": &fixture.api_key.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();
        assert!(matches!(
            resolve_initiated_context(&fixture.state, &auth, &fixture.conversation.id).await,
            Err(AppError::Unauthorized(_))
        ));
        fixture
            .state
            .db
            .collection::<ApiKey>(API_KEYS)
            .replace_one(doc! { "_id": &fixture.api_key.id }, &fixture.api_key)
            .await
            .unwrap();
        fixture
            .state
            .db
            .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &fixture.bot.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();
        assert!(matches!(
            resolve_initiated_context(&fixture.state, &auth, &fixture.conversation.id).await,
            Err(AppError::ChannelBotInactive(_))
        ));
        fixture
            .state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();
        assert!(matches!(
            resolve_initiated_context(&fixture.state, &auth, &fixture.conversation.id).await,
            Err(AppError::NotFound(_))
        ));
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_initiated_content_capability_and_owner_session() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_content").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        enable_initiated(&mut fixture).await;
        let mut auth = api_key_auth_user(&fixture.api_key);
        let adapter = RecordingSendAdapter::default();
        for message in [
            body(None, None),
            body(Some(""), None),
            body(None, Some(serde_json::json!({ "card": {} }))),
            body(Some("hello"), Some(serde_json::json!({ "card": {} }))),
            body(
                Some("hello"),
                Some(serde_json::json!({ "interaction_thread_id": "interaction:app:secret" })),
            ),
        ] {
            let mut request = send_body(&fixture, None);
            request.message = message;
            assert!(matches!(
                send_with_adapter(&fixture, &auth, request, &adapter).await,
                Err(AppError::ValidationError(_))
            ));
        }
        let unsupported = crate::services::channel_adapters::openclaw::OpenClawAdapter;
        assert!(matches!(
            send_with_adapter(&fixture, &auth, send_body(&fixture, None), &unsupported).await,
            Err(AppError::ChannelPlatformSendUnsupported)
        ));
        for method in [AuthMethod::Session, AuthMethod::AccessToken] {
            auth.auth_method = method;
            auth.api_key_id = None;
            send_with_adapter(&fixture, &auth, send_body(&fixture, None), &adapter)
                .await
                .unwrap();
        }
        auth.oauth_client_id = Some("external-app".into());
        assert!(
            resolve_initiated_context(&fixture.state, &auth, &fixture.conversation.id)
                .await
                .is_err_and(|error| error.is_forbidden())
        );
        let mut mismatch = fixture.bot.clone();
        mismatch.user_id = Uuid::new_v4().to_string();
        assert!(matches!(
            validate_conversation_bot_scope(&fixture.conversation, &mismatch),
            Err(AppError::Conflict(_))
        ));
        mismatch = fixture.bot.clone();
        mismatch.platform = "discord".into();
        assert!(matches!(
            validate_conversation_bot_scope(&fixture.conversation, &mismatch),
            Err(AppError::Conflict(_))
        ));
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_initiated_rate_limit_runs_before_authentication_or_lookup() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_rate").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        fixture.state.per_conversation_initiate_limiter =
            std::sync::Arc::new(crate::mw::rate_limit::PerChannelEventLimiter::new(1, 1));
        let request = |conversation_id: &str| {
            Request::builder()
                .method("POST")
                .uri("/api/v1/channel-relay/send")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({ "conversation_id": conversation_id, "message": { "text": "hello" } }).to_string(),
                ))
                .unwrap()
        };
        for _ in 0..2 {
            assert!(
                matches!(send_message(State(fixture.state.clone()), request("bogus")).await,
                Err(AppError::ValidationError(message)) if message == "conversation_id must be a UUID")
            );
        }
        let missing_id = Uuid::new_v4().to_string();
        assert!(matches!(
            send_message(State(fixture.state.clone()), request(&missing_id)).await,
            Err(AppError::Unauthorized(_))
        ));
        assert!(matches!(
            send_message(State(fixture.state.clone()), request(&missing_id)).await,
            Err(AppError::RateLimited)
        ));
        fixture.state.db.drop().await.unwrap();
    }

    #[test]
    fn edit_conversation_id_resolution_prefers_message_addresses() {
        for (outbound, inbound, route, expected) in [
            (Some("outbound"), Some("inbound"), "route", Some("outbound")),
            (None, Some("inbound"), "route", Some("inbound")),
            (None, None, "route", Some("route")),
            (Some(""), Some("inbound"), "*", Some("inbound")),
            (Some("*"), Some(""), "route", Some("route")),
            (None, None, "*", None),
            (None, None, "", None),
            (None, None, "   ", None),
        ] {
            let result = resolve_edit_conversation_id(outbound, inbound, route);
            match expected {
                Some(id) => assert_eq!(result.unwrap(), id),
                None => assert!(matches!(
                    result,
                    Err(AppError::ChannelConversationNotAddressable)
                )),
            }
        }
    }

    #[tokio::test]
    async fn channel_edit_resolves_initiated_and_legacy_addresses_before_dispatch() {
        use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
        // Exercise actual auth/context loading and dispatch for all new native
        // platforms, including legacy anchors on wildcard routes.
        for (platform, initiated, outbound_address, inbound_address, route, expected) in [
            (
                "telegram",
                true,
                Some("outbound-chat"),
                Some("other-chat"),
                "*",
                Some("outbound-chat"),
            ),
            (
                "discord",
                true,
                Some("outbound-chat"),
                None,
                "*",
                Some("outbound-chat"),
            ),
            (
                "telegram-new",
                true,
                Some("outbound-chat"),
                None,
                "*",
                Some("outbound-chat"),
            ),
            (
                "slack",
                true,
                Some("outbound-chat"),
                None,
                "*",
                Some("outbound-chat"),
            ),
            (
                "telegram",
                false,
                None,
                Some("inbound-chat"),
                "*",
                Some("inbound-chat"),
            ),
            (
                "discord",
                false,
                None,
                Some("inbound-chat"),
                "*",
                Some("inbound-chat"),
            ),
            (
                "slack",
                false,
                None,
                Some("inbound-chat"),
                "*",
                Some("inbound-chat"),
            ),
            (
                "telegram",
                false,
                None,
                None,
                "route-chat",
                Some("route-chat"),
            ),
            ("telegram", false, None, None, "*", None),
            ("telegram", true, None, None, "*", None),
        ] {
            let Some(mut fixture) = setup_reply_token_fixture("channel_edit_address").await else {
                eprintln!("no local MongoDB available");
                return;
            };
            fixture.bot.platform = platform.into();
            if platform == "telegram-new" {
                fixture.bot.credential_source = "platform".into();
            }
            fixture.conversation.platform = platform.into();
            fixture.conversation.platform_conversation_id = route.into();
            fixture.message.platform = platform.into();
            fixture.message.platform_conversation_id = inbound_address.map(str::to_string);
            fixture.outbound_message.platform = platform.into();
            fixture.outbound_message.platform_conversation_id =
                outbound_address.map(str::to_string);
            if initiated {
                fixture.outbound_message.reply_to_message_id = None;
            }
            let db = &fixture.state.db;
            for (collection, row) in [
                (
                    crate::models::channel_bot::COLLECTION_NAME,
                    bson::to_document(&fixture.bot).unwrap(),
                ),
                (
                    CONVERSATIONS,
                    bson::to_document(&fixture.conversation).unwrap(),
                ),
                (
                    crate::models::channel_message::COLLECTION_NAME,
                    bson::to_document(&fixture.message).unwrap(),
                ),
                (
                    crate::models::channel_message::COLLECTION_NAME,
                    bson::to_document(&fixture.outbound_message).unwrap(),
                ),
            ] {
                db.collection::<bson::Document>(collection)
                    .replace_one(doc! {"_id": row.get_str("_id").unwrap()}, row.clone())
                    .await
                    .unwrap();
            }
            let auth = api_key_auth_user(&fixture.api_key);
            let request = UpdateReplyRequest {
                message_id: fixture
                    .outbound_message
                    .platform_message_id
                    .clone()
                    .unwrap(),
                outbound_message_id: Some(fixture.outbound_message.id.clone()),
                reply: body(Some("Updated digest"), None),
            };
            let context = resolve_edit_request_context(
                &fixture.state,
                &HeaderMap::new(),
                Some(&auth),
                &request,
            )
            .await
            .unwrap();
            let adapter = RecordingSendAdapter {
                edit_platform: Some(platform),
                ..Default::default()
            };
            let audit_written = audit_service::notify_on_audit_write_for_user(
                "channel_relay.reply.edit",
                &fixture.bot.user_id,
            );
            let result = edit_resolved_reply(
                &fixture.state,
                &HeaderMap::new(),
                context,
                request,
                &adapter,
            )
            .await;
            if let Some(address) = expected {
                let response = result.unwrap().0;
                assert_eq!(response.upstream_message_id, "platform_reply_123");
                assert_eq!(
                    *adapter.edit_calls.lock().unwrap(),
                    vec![(address.into(), "platform_reply_123".into())]
                );
                assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
                let audit_id =
                    tokio::time::timeout(std::time::Duration::from_secs(5), audit_written)
                        .await
                        .unwrap()
                        .unwrap();
                let audit = db
                    .collection::<AuditLog>(AUDIT_LOG)
                    .find_one(doc! {"_id": audit_id})
                    .await
                    .unwrap()
                    .unwrap();
                let data = audit.event_data.unwrap();
                assert_eq!(
                    data["inbound_message_id"],
                    serde_json::json!(fixture.outbound_message.reply_to_message_id)
                );
                assert!(!data.to_string().contains("Updated digest"));
                let stored = db
                    .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
                    .find_one(doc! {"_id": &fixture.outbound_message.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(!stored.to_string().contains("Updated digest"));
                if initiated {
                    let claims = valid_reply_claims(&fixture);
                    insert_reply_token_use(&fixture, &claims).await;
                    let error = resolve_reply_token_edit_context(
                        &fixture.state,
                        &encode_reply_claims(&fixture.state, &claims),
                        &update_reply_request("platform_reply_123"),
                    )
                    .await
                    .unwrap_err();
                    assert!(matches!(error, AppError::NotFound(_)));
                }
            } else {
                assert!(matches!(
                    result,
                    Err(AppError::ChannelConversationNotAddressable)
                ));
                assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
                assert!(adapter.edit_calls.lock().unwrap().is_empty());
            }
            db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn channel_initiated_edit_updates_timestamp_and_audits_null_inbound_id() {
        use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_edit").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        fixture.bot.platform = "lark".into();
        fixture.conversation.platform = "lark".into();
        fixture.outbound_message.platform = "lark".into();
        fixture.outbound_message.reply_to_message_id = None;
        fixture.outbound_message.platform_message_id = Some("initiated-receipt".into());
        fixture.outbound_message.updated_at = Some(Utc::now() - chrono::Duration::hours(1));
        let db = &fixture.state.db;
        for (collection, row) in [
            (
                crate::models::channel_bot::COLLECTION_NAME,
                bson::to_document(&fixture.bot).unwrap(),
            ),
            (
                CONVERSATIONS,
                bson::to_document(&fixture.conversation).unwrap(),
            ),
            (
                crate::models::channel_message::COLLECTION_NAME,
                bson::to_document(&fixture.outbound_message).unwrap(),
            ),
        ] {
            db.collection::<bson::Document>(collection)
                .replace_one(doc! { "_id": row.get_str("_id").unwrap() }, row.clone())
                .await
                .unwrap();
        }
        let auth = api_key_auth_user(&fixture.api_key);
        let request = UpdateReplyRequest {
            message_id: "initiated-receipt".into(),
            outbound_message_id: None,
            reply: body(Some("Updated digest"), None),
        };
        let context =
            resolve_edit_request_context(&fixture.state, &HeaderMap::new(), Some(&auth), &request)
                .await
                .unwrap();
        let adapter = RecordingSendAdapter {
            edit_platform: Some("lark"),
            ..Default::default()
        };
        let audit_written = audit_service::notify_on_audit_write_for_user(
            "channel_relay.reply.edit",
            &fixture.bot.user_id,
        );
        let response = edit_resolved_reply(
            &fixture.state,
            &HeaderMap::new(),
            context,
            request,
            &adapter,
        )
        .await
        .unwrap()
        .0;
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            *adapter.edit_calls.lock().unwrap(),
            vec![("chat_123".into(), "initiated-receipt".into())]
        );
        let updated = channel_relay_service::get_message(db, &fixture.outbound_message.id)
            .await
            .unwrap();
        assert!(updated.updated_at > fixture.outbound_message.updated_at);
        assert_eq!(
            updated.updated_at.unwrap().timestamp_millis(),
            chrono::DateTime::parse_from_rfc3339(&response.edited_at)
                .unwrap()
                .timestamp_millis()
        );
        let audit_id = tokio::time::timeout(std::time::Duration::from_secs(5), audit_written)
            .await
            .unwrap()
            .unwrap();
        let audit = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find_one(doc! { "_id": audit_id })
            .await
            .unwrap()
            .unwrap();
        let data = audit.event_data.unwrap();
        assert_eq!(
            data.get("inbound_message_id"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(data["outbound_message_id"], fixture.outbound_message.id);
        // The existing reply-token binding still rejects an initiated row before dispatch.
        let claims = valid_reply_claims(&fixture);
        insert_reply_token_use(&fixture, &claims).await;
        let error = resolve_reply_token_edit_context(
            &fixture.state,
            &encode_reply_claims(&fixture.state, &claims),
            &update_reply_request("initiated-receipt"),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::NotFound(_)));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_initiated_json_errors_report_unknown_fields_and_wrong_types() {
        let Some(fixture) = setup_reply_token_fixture("channel_initiated_json").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        for (payload, detail) in [
            (
                serde_json::json!({ "conversation_id": fixture.conversation.id, "message": { "text": "hi" }, "message_id": "anchor" }),
                "unknown field `message_id`",
            ),
            (
                serde_json::json!({ "conversation_id": 123, "message": { "text": "hi" } }),
                "expected a string",
            ),
        ] {
            let request = Request::builder()
                .method("POST")
                .uri("/api/v1/channel-relay/send")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(payload.to_string()))
                .unwrap();
            assert!(
                matches!(send_message(State(fixture.state.clone()), request).await,
                Err(AppError::ValidationError(message)) if message.contains(detail))
            );
        }
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn target_discovery_preserves_order_and_query_count() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        let mut f = setup_reply_token_fixture("target_page").await.unwrap();
        let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = commands.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                let collection = event.command.get_str(&event.command_name).unwrap_or("");
                observed
                    .lock()
                    .unwrap()
                    .push(format!("{}:{collection}", event.command_name));
            }
        });
        let monitored = crate::test_utils::connect_test_database_with_command_handler(
            "target_monitor",
            handler,
        )
        .await
        .unwrap();
        let mut ids = vec![f.conversation.id.clone()];
        let rows = (1..100)
            .map(|i| {
                let mut row = f.conversation.clone();
                row.id = Uuid::new_v4().to_string();
                ids.push(row.id.clone());
                let (platform, target) = match i {
                    1 => ("x", "post:123"),
                    2 => ("x", "456"),
                    3 => ("legacy", "chat"),
                    4 => ("telegram", "*"),
                    _ => ("telegram", "chat"),
                };
                row.platform = platform.into();
                row.platform_conversation_id = target.into();
                row
            })
            .collect::<Vec<_>>();
        f.state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .insert_many(&rows)
            .await
            .unwrap();
        f.state.db = monitored.client().database(f.state.db.name());
        commands.lock().unwrap().clear();
        let page = list_agent_conversations(
            State(f.state.clone()),
            api_key_auth_user(&f.api_key),
            Query(ListMessagesQuery {
                page: 1,
                per_page: 100,
            }),
        )
        .await
        .unwrap()
        .0;
        ids.sort();
        assert_eq!(
            page.conversations
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            *commands.lock().unwrap(),
            [
                format!("find:{API_KEYS}"),
                format!("aggregate:{CONVERSATIONS}"),
                format!("find:{CONVERSATIONS}")
            ]
        );
        for (i, expected) in [
            (0, (false, false, false)),
            (1, (true, true, true)),
            (2, (true, false, false)),
            (3, (false, true, true)),
        ] {
            let c = page
                .conversations
                .iter()
                .find(|c| c.id == rows[i].id)
                .unwrap();
            assert_eq!(
                (
                    c.addressable,
                    c.capabilities.outbound.initiated_send,
                    !c.capabilities.media.outbound.is_empty()
                ),
                expected
            );
        }
        f.state.db.drop().await.unwrap();
        monitored.drop().await.unwrap();
    }

    #[tokio::test]
    async fn target_adapter_controls_discovery_send_and_original_reply() {
        let mut f = setup_platform_reply_fixture("target_modes", "test-targets")
            .await
            .unwrap();
        enable_initiated(&mut f).await;
        let auth = api_key_auth_user(&f.api_key);
        let adapter = resolve_adapter("test-targets", &f.state.token_exchange_cache).unwrap();
        for limited in [false, true] {
            if limited {
                f.conversation.platform_conversation_id = "text-only".into();
                enable_initiated(&mut f).await;
            }
            let page = list_agent_conversations(
                State(f.state.clone()),
                auth.clone(),
                Query(ListMessagesQuery {
                    page: 1,
                    per_page: 100,
                }),
            )
            .await
            .unwrap()
            .0;
            let caps = &page.conversations[0].capabilities;
            assert_eq!(caps.outbound.initiated_send, !limited);
            assert_eq!(caps.media.outbound.is_empty(), limited);
            let result = send_with_adapter(&f, &auth, send_body(&f, None), adapter.as_ref()).await;
            if limited {
                assert!(matches!(
                    result,
                    Err(AppError::ChannelPlatformSendUnsupported)
                ));
                let mut wrong = auth.clone();
                wrong.api_key_id = Some("wrong".into());
                assert!(matches!(
                    send_with_adapter(&f, &wrong, send_body(&f, None), adapter.as_ref()).await,
                    Err(AppError::Forbidden(_))
                ));
            } else {
                result.unwrap();
            }
        }
        for (original, route) in [(Some("text-only"), "*"), (None, "text-only")] {
            f.message.platform_conversation_id = original.map(str::to_owned);
            f.conversation.platform_conversation_id = route.into();
            let context = ReplyRequestContext {
                original: f.message.clone(),
                conversation: f.conversation.clone(),
                attributed_api_key_id: f.api_key.id.clone(),
                validated_bot: Some(f.bot.clone()),
                reply_claims: None,
            };
            let mut request = reply_request(&f.message.id);
            request.reply.attachments.push(
                serde_json::from_value(serde_json::json!({
                    "kind":"image","source":{"type":"base64","data":"YQ=="}
                }))
                .unwrap(),
            );
            assert!(matches!(
                deliver_async_reply(
                    &f.state,
                    &HeaderMap::new(),
                    context,
                    request,
                    adapter.as_ref()
                )
                .await,
                Err(AppError::ChannelMediaUnsupported)
            ));
        }
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_initiated_discovery_scopes_and_paginates_capabilities() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_discovery").await
        else {
            eprintln!("no local MongoDB available");
            return;
        };
        enable_initiated(&mut fixture).await;
        for (index, platform, address) in [
            (1, "telegram", "*"),
            (2, "device", "sensor"),
            (3, "openclaw", "chat"),
            (4, "telegram", "foreign"),
            (5, "telegram", "inactive"),
        ] {
            let mut row = fixture.conversation.clone();
            row.id = Uuid::new_v4().to_string();
            row.platform = platform.into();
            row.platform_conversation_id = address.into();
            if index == 4 {
                row.agent_api_key_id = "foreign-key".into();
            }
            if index == 5 {
                row.is_active = false;
            }
            fixture
                .state
                .db
                .collection::<ChannelConversation>(CONVERSATIONS)
                .insert_one(&row)
                .await
                .unwrap();
        }
        let auth = api_key_auth_user(&fixture.api_key);
        let response = list_agent_conversations(
            State(fixture.state.clone()),
            auth.clone(),
            Query(ListMessagesQuery {
                page: 1,
                per_page: 100,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.total, 4);
        assert!(
            response
                .conversations
                .iter()
                .any(|row| row.platform == "device"
                    && !row.addressable
                    && !row.capabilities.outbound.initiated_send)
        );
        assert!(
            response
                .conversations
                .iter()
                .any(|row| row.platform == "telegram"
                    && !row.addressable
                    && row.capabilities.outbound.initiated_send)
        );
        assert!(
            response
                .conversations
                .iter()
                .any(|row| row.platform == "openclaw" && !row.capabilities.outbound.initiated_send)
        );
        let page = list_agent_conversations(
            State(fixture.state.clone()),
            auth.clone(),
            Query(ListMessagesQuery {
                page: 2,
                per_page: 2,
            }),
        )
        .await
        .unwrap()
        .0;
        crate::api_docs::contract_tests::check_json(
            "/api/v1/channel-relay/conversations",
            "get",
            "200",
            &serde_json::to_value(&page).unwrap(),
        );
        assert_eq!(page.conversations.len(), 2);
        assert_eq!(page.total, 4);
        let json = serde_json::to_value(response).unwrap();
        assert!(
            json["conversations"][0]
                .get("platform_conversation_id")
                .is_none()
        );
        for method in [
            AuthMethod::Session,
            AuthMethod::AccessToken,
            AuthMethod::Relay,
            AuthMethod::Delegated,
            AuthMethod::ServiceAccount,
        ] {
            let mut denied = auth.clone();
            denied.auth_method = method;
            assert!(matches!(
                list_agent_conversations(
                    State(fixture.state.clone()),
                    denied,
                    Query(ListMessagesQuery {
                        page: 1,
                        per_page: 1
                    })
                )
                .await,
                Err(AppError::Forbidden(_))
            ));
        }
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_initiated_router_admits_humans_and_keeps_opt_in_human_only() {
        use crate::models::{
            session::Session,
            user::{User, UserType},
        };
        use axum::{
            body::{Body, to_bytes},
            http::StatusCode,
        };
        use tower::ServiceExt;

        let Some(mut fixture) = setup_reply_token_fixture("channel_initiated_router").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        enable_initiated(&mut fixture).await;
        let db = &fixture.state.db;
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &fixture.conversation.user_id,
                UserType::Person,
            ))
            .await
            .unwrap();
        let now = Utc::now();
        db.collection::<Session>(crate::models::session::COLLECTION_NAME)
            .insert_one(Session {
                purpose: Some(crate::models::session::SessionPurpose::Authenticated),
                mfa_method: None,
                mfa_assured: Some(false),
                mfa_exemption: None,
                federation: None,
                id: Uuid::new_v4().to_string(),
                user_id: fixture.conversation.user_id.clone(),
                token_hash: crate::crypto::token::hash_token("channel-test-session"),
                ip_address: None,
                user_agent: None,
                expires_at: now + chrono::Duration::hours(1),
                revoked: false,
                created_at: now,
                last_active_at: now,
            })
            .await
            .unwrap();
        // A real unsupported platform exercises every gate without a provider call.
        db.collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": { "platform": "openclaw" } },
            )
            .await
            .unwrap();
        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &fixture.bot.id },
                doc! { "$set": { "platform": "openclaw" } },
            )
            .await
            .unwrap();
        db.collection::<ApiKey>(API_KEYS)
            .update_one(
                doc! { "_id": &fixture.api_key.id },
                doc! { "$set": {
                    "key_hash": crate::crypto::token::hash_token("nyxid_ag_fixture")
                } },
            )
            .await
            .unwrap();
        let token = jwt::generate_access_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &Uuid::parse_str(&fixture.conversation.user_id).unwrap(),
            "read write",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let (_, private) = crate::routes::build_router();
        let app = private.with_state(fixture.state.clone());
        for (header, value) in [
            ("cookie", "nyx_session=channel-test-session".to_string()),
            ("authorization", format!("Bearer {token}")),
            ("authorization", "Bearer nyxid_ag_fixture".to_string()),
        ] {
            let response = app.clone().oneshot(Request::builder()
                .method("POST").uri("/api/v1/channel-relay/send")
                .header(header, value).header("content-type", "application/json")
                .body(Body::from(serde_json::json!({
                    "conversation_id": fixture.conversation.id, "message": { "text": "hello" }
                }).to_string())).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
            let json: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            assert_eq!(json["error_code"], 10010);
        }
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!(
                        "/api/v1/channel-conversations/{}",
                        fixture.conversation.id
                    ))
                    .header("authorization", "Bearer nyxid_ag_fixture")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"allow_agent_initiated":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        db.drop().await.unwrap();
    }

    fn body(text: Option<&str>, metadata: Option<serde_json::Value>) -> AsyncReplyBody {
        AsyncReplyBody {
            attachments: vec![],
            text: text.map(String::from),
            metadata,
        }
    }

    fn reply_request(message_id: &str) -> AsyncReplyRequest {
        AsyncReplyRequest {
            thread_reply: false,
            message_id: message_id.to_string(),
            reply: body(Some("hello"), None),
        }
    }

    fn update_reply_request(platform_message_id: &str) -> UpdateReplyRequest {
        UpdateReplyRequest {
            message_id: platform_message_id.to_string(),
            outbound_message_id: None,
            reply: body(Some("hello"), None),
        }
    }

    fn bearer_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}")
                .parse()
                .expect("authorization header"),
        );
        headers
    }

    fn api_key_auth_user(api_key: &ApiKey) -> AuthUser {
        AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            assistant_turn_fence: None,
            assistant_chat: None,
            user_id: Uuid::parse_str(&api_key.user_id).expect("valid api key user id"),
            session_id: None,
            scope: api_key.scopes.clone(),
            acting_client_id: None,
            oauth_client_id: None,
            token_jti: None,
            oauth_lineage: None,
            approval_owner_user_id: None,
            auth_method: crate::mw::auth::AuthMethod::ApiKey,
            allow_all_services: api_key.allow_all_services,
            allow_all_nodes: api_key.allow_all_nodes,
            allowed_service_ids: api_key.allowed_service_ids.clone(),
            resource_uris: None,
            allowed_node_ids: api_key.allowed_node_ids.clone(),
            api_key_id: Some(api_key.id.clone()),
            api_key_name: Some(api_key.name.clone()),
            api_key_credential_id: None,
            api_key_purpose: api_key.purpose,
            api_key_client_id: api_key
                .client_ownership
                .as_ref()
                .map(|app| app.client_id.clone()),
            rate_limit_per_second: api_key.rate_limit_per_second,
            rate_limit_burst: api_key.rate_limit_burst,
            ip_address: None,
            user_agent: None,
        }
    }

    fn auth_user_with_method(method: crate::mw::auth::AuthMethod) -> AuthUser {
        AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            assistant_turn_fence: None,
            assistant_chat: None,
            user_id: Uuid::new_v4(),
            session_id: None,
            scope: "openid profile email proxy".to_string(),
            acting_client_id: None,
            oauth_client_id: None,
            token_jti: None,
            oauth_lineage: None,
            approval_owner_user_id: None,
            auth_method: method,
            allow_all_services: true,
            allow_all_nodes: true,
            allowed_service_ids: vec![],
            resource_uris: None,
            allowed_node_ids: vec![],
            api_key_id: Some("key-1".to_string()),
            api_key_name: Some("agent".to_string()),
            api_key_credential_id: None,
            api_key_purpose: crate::models::api_key::ApiKeyPurpose::General,
            api_key_client_id: None,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        }
    }

    #[test]
    fn reject_relay_auth_blocks_relay_but_allows_api_key() {
        use crate::mw::auth::AuthMethod;
        // A relay token carries an agent-key id, so without this guard it would
        // pass the conversation.agent_api_key_id equality check on the reply path.
        assert!(reject_relay_auth(&auth_user_with_method(AuthMethod::Relay)).is_err());
        // Genuine agent API keys and other methods are unaffected.
        assert!(reject_relay_auth(&auth_user_with_method(AuthMethod::ApiKey)).is_ok());
    }

    async fn insert_reply_token_use(
        fixture: &ReplyTokenFixture,
        claims: &jwt::RelayReplyClaims,
    ) -> usize {
        let count_before = fixture
            .state
            .db
            .collection::<ReplyTokenUse>(REPLY_TOKEN_USES)
            .count_documents(doc! {})
            .await
            .expect("count reply token uses before");

        let exp_at =
            chrono::DateTime::from_timestamp(claims.exp + REPLY_TOKEN_USE_TTL_BUFFER_SECS, 0)
                .expect("valid exp_at");
        fixture
            .state
            .db
            .collection::<ReplyTokenUse>(REPLY_TOKEN_USES)
            .insert_one(&ReplyTokenUse {
                id: claims.jti.clone(),
                exp_at,
                api_key_id: claims.api_key_id.clone(),
                conversation_id: claims.conversation_id.clone(),
                consumed_at: Utc::now(),
            })
            .await
            .expect("insert reply token use");

        count_before as usize
    }

    fn encode_reply_claims(state: &AppState, claims: &jwt::RelayReplyClaims) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(state.jwt_keys.kid.clone());
        encode(&header, claims, &state.jwt_keys.encoding).expect("encode relay reply token")
    }

    fn valid_reply_claims(fixture: &ReplyTokenFixture) -> jwt::RelayReplyClaims {
        let now = Utc::now().timestamp();
        jwt::RelayReplyClaims {
            iss: fixture.state.config.jwt_issuer.clone(),
            aud: jwt::RELAY_REPLY_AUDIENCE.to_string(),
            exp: now + fixture.state.config.jwt_relay_reply_ttl_secs,
            iat: now,
            jti: Uuid::new_v4().to_string(),
            token_type: jwt::RELAY_REPLY_TOKEN_TYPE.to_string(),
            api_key_id: fixture.api_key.id.clone(),
            conversation_id: fixture.conversation.id.clone(),
            inbound_message_id: fixture.message.id.clone(),
            platform: fixture.conversation.platform.clone(),
        }
    }

    fn valid_reply_token(fixture: &ReplyTokenFixture) -> String {
        jwt::generate_relay_reply_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &fixture.api_key.id,
            &fixture.conversation.id,
            &fixture.message.id,
            &fixture.conversation.platform,
        )
        .expect("generate relay reply token")
    }

    fn setup_reply_token_fixture(prefix: &str) -> impl Future<Output = Option<ReplyTokenFixture>> {
        setup_platform_reply_fixture(prefix, "telegram")
    }

    async fn setup_platform_reply_fixture(
        prefix: &str,
        platform: &str,
    ) -> Option<ReplyTokenFixture> {
        let db = connect_test_database(prefix).await?;
        let state = test_app_state(db.clone());
        let now = Utc::now();
        let user_id = Uuid::new_v4().to_string();
        let api_key = ApiKey {
            permission_policy_id: None,
            id: Uuid::new_v4().to_string(),
            user_id: user_id.clone(),
            name: "agent".to_string(),
            key_prefix: "nyxid_ag".to_string(),
            key_hash: "deadbeef".repeat(8),
            scopes: "read write".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: now,
            rotation_predecessor_id: None,
            client_ownership: None,
            machine_external_grants_present: false,
            state_version: 1,
            updated_at: Some(now),
            description: None,
            allowed_service_ids: vec![],
            allowed_platform_service_ids: Vec::new(),
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: vec![],
            allow_all_services: true,
            allow_auto_connected_services: false,
            allow_all_nodes: true,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: Some("codex".to_string()),
            callback_url: Some("https://agent.example.com/callback".to_string()),
            purpose: Default::default(),
            scheduled_write_enabled: false,
        };

        let mut bot = ChannelBot {
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            id: Uuid::new_v4().to_string(),
            user_id: user_id.clone(),
            platform: platform.to_string(),
            label: "Test Bot".to_string(),
            credential_source: "user".to_string(),
            connection_id: None,
            poll_cursor: None,
            poll_lease_until: None,
            last_polled_at: None,
            poll_backoff_until: None,
            poll_error_count: 0,
            last_poll_notice: None,
            error: None,
            credential_continuity: None,
            secret_context_versions: Default::default(),
            registration_pin_encrypted: None,
            webhook_secret_encrypted: None,
            managed_setup: None,
            bot_token_encrypted: vec![],
            platform_bot_id: "bot_123".to_string(),
            platform_bot_username: "test_bot".to_string(),
            webhook_registered: true,
            webhook_secret_hash: "secret".to_string(),
            app_id: None,
            app_secret_encrypted: None,
            lark_verification_token_encrypted: None,
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "active".to_string(),
            is_active: true,
            created_at: now,
            updated_at: now,
        };

        let token: &[u8] = if matches!(platform, "lark" | "feishu") {
            b"app:secret"
        } else {
            b"bot-token"
        };
        BotSecret::Token
            .set(&state.encryption_keys, &mut bot, token)
            .await;

        let conversation = ChannelConversation {
            activity_callback: None,
            id: Uuid::new_v4().to_string(),
            user_id: user_id.clone(),
            channel_bot_id: Some(bot.id.clone()),
            platform: platform.to_string(),
            platform_conversation_id: "chat_123".to_string(),
            platform_conversation_type: if platform == "telegram" {
                "private"
            } else {
                "group"
            }
            .into(),
            platform_sender_id: None,
            agent_api_key_id: api_key.id.clone(),
            default_agent: false,
            allow_agent_initiated: false,
            is_active: true,
            last_message_at: None,
            created_at: now,
            updated_at: now,
        };

        let message = ChannelMessage {
            text_completeness: None,
            effective_attachment_filenames: Vec::new(),
            guest_transport_audience: None,
            guest_transport_shared_room_verified: false,
            guest_relay: None,
            hosted_guest_selector_unavailable: false,
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            duplicate_of_media_key: None,
            original_message: None,
            meta_authority: None,
            nyxbot_admission: None,
            thread_context: None,
            activity: None,
            platform_send: None,
            attachments: vec![],
            id: Uuid::new_v4().to_string(),
            channel_bot_id: Some(bot.id.clone()),
            conversation_id: conversation.id.clone(),
            platform_conversation_id: Some(conversation.platform_conversation_id.clone()),
            user_id,
            direction: "inbound".to_string(),
            platform: conversation.platform.clone(),
            platform_message_id: Some("msg_123".to_string()),
            native_event_id: None,
            sender_platform_id: Some("user_123".to_string()),
            sender_display_name: Some("Alice".to_string()),
            content_type: "text".to_string(),
            thread_id: None,
            agent_api_key_id: Some(api_key.id.clone()),
            callback_status: Some("delivered".to_string()),
            callback_failure_reason: None,
            callback_http_status: None,
            telegram_media_callback: None,
            callback_disposition: None,
            reply_to_message_id: None,
            platform_reply_message_id: None,
            reply_to_platform_message_id: None,
            created_at: now,
            updated_at: None,
        };

        let outbound_message = ChannelMessage {
            text_completeness: None,
            effective_attachment_filenames: Vec::new(),
            guest_transport_audience: None,
            guest_transport_shared_room_verified: false,
            guest_relay: None,
            hosted_guest_selector_unavailable: false,
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            duplicate_of_media_key: None,
            original_message: None,
            meta_authority: None,
            nyxbot_admission: None,
            thread_context: None,
            activity: None,
            platform_send: None,
            attachments: vec![],
            id: Uuid::new_v4().to_string(),
            channel_bot_id: Some(bot.id.clone()),
            conversation_id: conversation.id.clone(),
            platform_conversation_id: Some(conversation.platform_conversation_id.clone()),
            user_id: api_key.user_id.clone(),
            direction: "outbound".to_string(),
            platform: conversation.platform.clone(),
            platform_message_id: Some("platform_reply_123".to_string()),
            native_event_id: None,
            sender_platform_id: None,
            sender_display_name: None,
            content_type: "text".to_string(),
            thread_id: None,
            agent_api_key_id: Some(api_key.id.clone()),
            callback_status: None,
            callback_failure_reason: None,
            callback_http_status: None,
            telegram_media_callback: None,
            callback_disposition: None,
            reply_to_message_id: Some(message.id.clone()),
            platform_reply_message_id: None,
            reply_to_platform_message_id: None,
            created_at: now,
            updated_at: Some(now),
        };

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(&api_key)
            .await
            .expect("insert api key");
        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(&bot)
            .await
            .expect("insert bot");
        db.collection::<ChannelConversation>(CONVERSATIONS)
            .insert_one(&conversation)
            .await
            .expect("insert conversation");
        db.collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .insert_one(&message)
            .await
            .expect("insert message");
        db.collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .insert_one(&outbound_message)
            .await
            .expect("insert outbound message");

        Some(ReplyTokenFixture {
            state,
            api_key,
            bot,
            conversation,
            message,
            outbound_message,
        })
    }

    async fn prepare_guest_relay_fixture(
        db: &mongodb::Database,
        bot: &mut ChannelBot,
        route_id: &str,
    ) {
        use crate::services::channel_guest_access::{self as guest, PilotSelection};
        use crate::services::{audit_service::AuditActor, channel_routing_service};
        crate::test_utils::init_test_audit_chain_hmac_key();
        bot.guest_access_v1 = true;
        bot.guest_access_v1_revision = 1;
        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&bot.id},
                doc! {"$set":{
                    "guest_access_v1":true,"guest_access_v1_revision":1_i64,
                }},
            )
            .await
            .unwrap();
        let route = db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .find_one(doc! {"_id":route_id})
            .await
            .unwrap()
            .unwrap();
        channel_routing_service::update_conversation_with_guest_key(
            db,
            route_id,
            &route.user_id,
            None,
            None,
            None,
            None,
            Some(true),
        )
        .await
        .unwrap();
        guest::set_pilot(
            db,
            PilotSelection {
                fleet: true,
                bot_ids: None,
            },
            &AuditActor {
                user_id: bot.user_id.clone(),
                api_key_id: None,
                api_key_name: None,
                ip_address: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn channel_guest_relay_shared_key_stays_ordinary_and_unused_dedication_can_be_released() {
        use crate::services::{
            channel_guest_access::{self as guest, PilotSelection},
            channel_routing_service as routing,
            feature_flag_service::{self as flags, FlagTarget},
            security_readiness_service::ready_test_replica,
        };
        let fixture = setup_reply_token_fixture("guest_relay_dedication")
            .await
            .unwrap();
        let db = &fixture.state.db;
        let bot = &fixture.bot;
        let route = &fixture.conversation;
        let mut sibling = route.clone();
        sibling.id = Uuid::new_v4().to_string();
        sibling.platform_conversation_id = "unrelated-chat".into();
        db.collection::<ChannelConversation>(CONVERSATIONS)
            .insert_one(&sibling)
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&bot.id},
                doc! {"$set":{
                    "guest_access_v1":true,"guest_access_v1_revision":1_i64,
                }},
            )
            .await
            .unwrap();
        crate::test_utils::init_test_audit_chain_hmac_key();
        guest::set_pilot(
            db,
            PilotSelection {
                fleet: true,
                bot_ids: None,
            },
            &crate::services::audit_service::AuditActor {
                user_id: bot.user_id.clone(),
                api_key_id: None,
                api_key_name: None,
                ip_address: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
        ready_test_replica(db).await;
        flags::set_platform_override(db, guest::FLAG, &FlagTarget::Global, true, &bot.user_id)
            .await
            .unwrap();
        let mut tx = db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        guest::update_activation_in_session(db, &mut tx, true)
            .await
            .unwrap();
        tx.commit_transaction().await.unwrap();

        assert_eq!(
            routing::guest_access_state(db, route).await.unwrap(),
            "ordinary_dedicated_key_required"
        );
        let assign = |enabled| {
            routing::update_conversation_with_guest_key(
                db,
                &route.id,
                &route.user_id,
                None,
                None,
                None,
                None,
                Some(enabled),
            )
        };
        assert!(matches!(assign(true).await, Err(AppError::Conflict(_))));
        db.collection::<ChannelConversation>(CONVERSATIONS)
            .delete_one(doc! {"_id":&sibling.id})
            .await
            .unwrap();
        let current = assign(true).await.unwrap();
        assert_eq!(
            routing::guest_access_state(db, &current).await.unwrap(),
            "guest_access"
        );
        let current = assign(false).await.unwrap();
        assert_eq!(
            routing::guest_access_state(db, &current).await.unwrap(),
            "ordinary_dedicated_key_required"
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn relay_selector_outage_dispatches_only_to_the_bound_hosted_route() {
        use crate::services::{
            channel_guest_access as guest,
            channel_inbound_service::{InboundDeps, InboundSource, process_inbound_messages},
            channel_retry_ingress::{self, IngressContext},
            feature_flag_service::{self as flags, FlagTarget},
            security_readiness_service::ready_test_replica,
        };
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let mut fixture = setup_reply_token_fixture("hosted_relay_selector_outage")
            .await
            .unwrap();
        let server = MockServer::start().await;
        let _callback_origin =
            crate::services::resource_adapter::register_test_origin(&server.uri());
        fixture.state.config.base_url = server.uri();
        let state = &fixture.state;
        let db = &state.db;
        let binding = Uuid::new_v4().to_string();
        let endpoint = format!("/api/v1/nyxbot/relay/{binding}");
        let callback_url = format!("{}{endpoint}", server.uri());
        Mock::given(path(&endpoint))
            .respond_with(ResponseTemplate::new(202))
            .expect(2)
            .mount(&server)
            .await;
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &fixture.bot.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        db.collection::<bson::Document>(API_KEYS)
            .update_one(
                doc! {"_id":&fixture.api_key.id},
                doc! {"$set":{"callback_url":&callback_url}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id":&fixture.conversation.id},
                doc! {"$set":{"platform_conversation_id":"1234"}},
            )
            .await
            .unwrap();
        prepare_guest_relay_fixture(db, &mut fixture.bot, &fixture.conversation.id).await;
        ready_test_replica(db).await;
        let flag = flags::set_platform_override(
            db,
            guest::FLAG,
            &FlagTarget::Global,
            true,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        db.collection::<bson::Document>(crate::models::feature_flag_override::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&flag.id},
                doc! {"$set":{"enabled":"unreadable"}},
            )
            .await
            .unwrap();
        let adapter = resolve_adapter("telegram", &state.token_exchange_cache).unwrap();
        let inbound = adapter
            .parse_inbound(
                br#"{
            "update_id":11,"message":{"message_id":21,"from":{"id":1234,"is_bot":false},
            "chat":{"id":1234,"type":"private"},"text":"test"}
        }"#,
            )
            .await
            .unwrap()
            .remove(0);
        let invoke = || {
            process_inbound_messages(
                InboundSource::Webhook,
                InboundDeps::from(state),
                &fixture.bot,
                adapter.as_ref(),
                std::slice::from_ref(&inbound),
            )
        };
        assert!(invoke().await.is_err());
        assert!(server.received_requests().await.unwrap().is_empty());
        db.collection::<bson::Document>(crate::models::nyxbot_channel::COLLECTION_NAME)
            .insert_one(doc! {"_id":&binding,"route_id":&fixture.conversation.id,
                "route_api_key_id":&fixture.api_key.id,"channel_bot_id":&fixture.bot.id,
                "transport":"direct","status":"active",
            })
            .await
            .unwrap();

        assert!(invoke().await.unwrap());
        let requests = server.received_requests().await.unwrap();
        let received = &requests[0];
        assert!(!received.headers.contains_key("x-nyxid-user-token"));
        let callback = received.headers["x-nyxid-callback-token"].to_str().unwrap();
        let claims =
            jwt::validate_relay_callback_token(&state.jwt_keys, &state.config, callback).unwrap();
        let source = channel_relay_service::get_message(db, &claims.message_id)
            .await
            .unwrap();
        assert!(source.hosted_guest_selector_unavailable);
        assert!(source.guest_relay.is_none());

        flags::set_platform_override(
            db,
            guest::FLAG,
            &FlagTarget::Global,
            false,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        db.collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&source.id},
                doc! {"$set":{"callback_status":"failed"}},
            )
            .await
            .unwrap();
        let live = channel_bot_service::get_bot(db, &fixture.bot.id)
            .await
            .unwrap();
        let retry_context = IngressContext {
            db,
            config: &state.config,
            jwt_keys: &state.jwt_keys,
            encryption_keys: &state.encryption_keys,
            rate_limiter: &state.per_channel_event_limiter,
        };
        channel_retry_ingress::deliver(
            &retry_context,
            &live,
            adapter.as_ref(),
            &inbound,
            "unused-retry-id",
        )
        .await
        .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[1].headers.contains_key("x-nyxid-user-token"));
        let retried = jwt::validate_relay_callback_token(
            &state.jwt_keys,
            &state.config,
            requests[1].headers["x-nyxid-callback-token"]
                .to_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(retried.message_id, source.id);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_guest_relay_ingress_retains_scope_through_retry_and_rollback() {
        use crate::services::{
            channel_guest_access::{self as guest, AnswerAudience},
            channel_inbound_service::{InboundDeps, InboundSource, process_inbound_messages},
            channel_retry_ingress::{self, IngressContext},
            feature_flag_service::{self as flags, FlagTarget},
            security_readiness_service::ready_test_replica,
        };
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

        let mut fixture = setup_reply_token_fixture("guest_relay_rollback")
            .await
            .expect("isolated MongoDB is required");
        let state = &fixture.state;
        let db = &state.db;
        let (_, router) = crate::routes::build_router_with_state(state.clone());
        let app = router.with_state(state.clone());
        let guest_http = |bearer: &str, body: serde_json::Value| {
            app.clone().oneshot(
                Request::post("/api/v1/channel-relay/guest-tools")
                    .header("authorization", format!("Bearer {bearer}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
        };
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &fixture.bot.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let server = MockServer::start().await;
        let _callback_origin =
            crate::services::resource_adapter::register_test_origin(&server.uri());
        Mock::given(path("/callback"))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        let callback_url = format!("{}/callback", server.uri());
        let raw_key = "nyxid_ag_guest_relay_test";
        db.collection::<bson::Document>(API_KEYS).update_one(
            doc! {"_id": &fixture.api_key.id},
            doc! {"$set": {"callback_url": &callback_url, "key_hash": crate::crypto::token::hash_token(raw_key)}},
        ).await.unwrap();
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id": &fixture.conversation.id},
                doc! {"$set": {"platform_conversation_id": "1234"}},
            )
            .await
            .unwrap();
        let adapter = resolve_adapter("telegram", &state.token_exchange_cache).unwrap();
        let mut inbound = adapter
            .parse_inbound(
                br#"{
            "update_id": 1, "message": {
                "message_id": 11, "from":{"id":1234,"is_bot":false},
                "chat":{"id":1234,"type":"private"}, "text": "test message"
            }
        }"#,
            )
            .await
            .unwrap()
            .remove(0);
        let send = |bot: ChannelBot, event: crate::services::channel_platform::InboundMessage| {
            let adapter = adapter.as_ref();
            async move {
                process_inbound_messages(
                    InboundSource::Webhook,
                    InboundDeps::from(state),
                    &bot,
                    adapter,
                    &[event],
                )
                .await
                .unwrap()
            }
        };
        assert!(send(fixture.bot.clone(), inbound.clone()).await);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].headers.contains_key("x-nyxid-user-token"));
        let broad_token = requests[0].headers["x-nyxid-user-token"].to_str().unwrap();
        let legacy = jwt::verify_token(&state.jwt_keys, &state.config, broad_token).unwrap();
        assert!(
            crate::mw::auth::ensure_relay_agent_key_active(db, &legacy)
                .await
                .is_ok()
        );
        assert!(
            crate::services::key_service::validate_api_key(db, raw_key)
                .await
                .is_ok()
        );

        prepare_guest_relay_fixture(db, &mut fixture.bot, &fixture.conversation.id).await;
        ready_test_replica(db).await;
        flags::set_platform_override(
            db,
            guest::FLAG,
            &FlagTarget::Global,
            true,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        let mut session = db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        guest::update_activation_in_session(db, &mut session, true)
            .await
            .unwrap();
        session.commit_transaction().await.unwrap();

        inbound.platform_message_id = "12".into();
        inbound.raw_data["message"]["message_id"] = serde_json::json!(12);
        inbound.raw_data["update_id"] = serde_json::json!(2);
        assert!(send(fixture.bot.clone(), inbound.clone()).await);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[1].headers.contains_key("x-nyxid-user-token"));
        let payload: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        let original_id = payload["message_id"].as_str().unwrap();
        let reply_token = payload["reply_token"].as_str().unwrap();
        let access_token = payload["guest_access_token"].as_str().unwrap();
        let empty = guest_http(access_token, serde_json::json!({"operation":"list"}))
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::OK);
        let empty: serde_json::Value =
            serde_json::from_slice(&to_bytes(empty.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(empty["tools"], serde_json::json!([]));
        assert!(
            guest_tools(
                State(state.clone()),
                bearer_headers(reply_token),
                Json(GuestToolsRequest::List),
            )
            .await
            .is_err()
        );
        assert!(
            jwt::validate_relay_reply_token(&state.jwt_keys, &state.config, reply_token).is_err()
        );
        let original = channel_relay_service::get_message(db, original_id)
            .await
            .unwrap();
        assert_eq!(
            original.guest_transport_audience,
            Some(AnswerAudience::Private)
        );
        assert!(original.guest_relay.is_some());
        assert!(
            crate::mw::auth::ensure_relay_agent_key_active(db, &legacy)
                .await
                .is_err()
        );
        assert!(
            crate::services::key_service::validate_api_key(db, raw_key)
                .await
                .is_err()
        );
        assert!(
            resolve_reply_token_message_context(state, reply_token, original_id, true)
                .await
                .is_ok()
        );
        assert!(
            resolve_reply_token_message_context(state, reply_token, &fixture.message.id, false)
                .await
                .is_err()
        );
        assert!(
            resolve_api_key_reply_context(
                state,
                &api_key_auth_user(&fixture.api_key),
                &reply_request(original_id)
            )
            .await
            .is_err()
        );

        let messages =
            db.collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME);
        messages
            .update_one(
                doc! {"_id": original_id},
                doc! {"$set": {"thread_id":"new-thread"}},
            )
            .await
            .unwrap();
        assert!(
            resolve_reply_token_message_context(state, reply_token, original_id, true)
                .await
                .is_err()
        );
        messages
            .update_one(
                doc! {"_id": original_id},
                doc! {"$set": {"thread_id":bson::Bson::Null}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(API_KEYS)
            .update_one(
                doc! {"_id": &fixture.api_key.id},
                doc! {"$unset": {"callback_url": ""}},
            )
            .await
            .unwrap();
        assert!(
            crate::mw::auth::ensure_relay_agent_key_active(db, &legacy)
                .await
                .is_err()
        );
        db.collection::<bson::Document>(API_KEYS)
            .update_one(
                doc! {"_id": &fixture.api_key.id},
                doc! {"$set": {"callback_url": &callback_url}},
            )
            .await
            .unwrap();
        messages
            .update_one(
                doc! {"_id": original_id},
                doc! {"$set": {"callback_status":"failed"}},
            )
            .await
            .unwrap();
        let retry_context = IngressContext {
            db,
            config: &state.config,
            jwt_keys: &state.jwt_keys,
            encryption_keys: &state.encryption_keys,
            rate_limiter: &state.per_channel_event_limiter,
        };
        let retry_bot = channel_bot_service::get_bot(db, &fixture.bot.id)
            .await
            .unwrap();
        channel_retry_ingress::deliver(
            &retry_context,
            &retry_bot,
            adapter.as_ref(),
            &inbound,
            "other-id",
        )
        .await
        .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(!requests[2].headers.contains_key("x-nyxid-user-token"));
        let retry: serde_json::Value = serde_json::from_slice(&requests[2].body).unwrap();
        assert_eq!(retry["message_id"], payload["message_id"]);

        let provider = MockServer::start().await;
        Mock::given(path("/botbot-token/sendMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true, "result": {"message_id": 99}
            })))
            .expect(1)
            .mount(&provider)
            .await;
        Mock::given(path("/botbot-token/editMessageText"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true, "result": {"message_id": 99}
            })))
            .expect(1)
            .mount(&provider)
            .await;
        let reply_adapter =
            crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(
                &provider.uri(),
            );
        let headers = bearer_headers(reply_token);
        let sent = async_reply_with_test_adapter(
            state,
            &headers,
            reply_request(original_id),
            &reply_adapter,
        )
        .await
        .unwrap()
        .0;
        assert_eq!(sent.platform_message_id.as_deref(), Some("99"));
        let retried_headers = bearer_headers(retry["reply_token"].as_str().unwrap());
        assert!(
            async_reply_with_test_adapter(
                state,
                &retried_headers,
                reply_request(original_id),
                &reply_adapter
            )
            .await
            .is_err()
        );
        let mut edit = update_reply_request("99");
        edit.outbound_message_id = Some(sent.message_id);
        let context = resolve_reply_token_edit_context(state, reply_token, &edit)
            .await
            .unwrap();
        let updated = edit_resolved_reply(state, &headers, context, edit, &reply_adapter)
            .await
            .unwrap()
            .0;
        assert_eq!(updated.upstream_message_id, "99");

        messages
            .update_one(
                doc! {"_id": original_id},
                doc! {"$set": {"callback_status":"failed"}},
            )
            .await
            .unwrap();
        flags::set_platform_override(
            db,
            guest::FLAG,
            &FlagTarget::Global,
            false,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        assert!(
            channel_retry_ingress::deliver(
                &retry_context,
                &retry_bot,
                adapter.as_ref(),
                &inbound,
                "other-id"
            )
            .await
            .is_ok()
        );
        assert!(
            resolve_reply_token_message_context(state, reply_token, original_id, true)
                .await
                .is_err()
        );
        let published = provider.received_requests().await.unwrap();
        assert_eq!(published.len(), 2);
        for request in published {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["chat_id"], "1234");
        }
        fixture.bot = channel_bot_service::get_bot(db, &fixture.bot.id)
            .await
            .unwrap();
        assert!(fixture.bot.diagnostics.guest_relay_work_present);
        assert!(send(fixture.bot.clone(), inbound.clone()).await);
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
        assert!(
            crate::mw::auth::ensure_relay_agent_key_active(db, &legacy)
                .await
                .is_err()
        );
        assert!(
            crate::services::key_service::validate_api_key(db, raw_key)
                .await
                .is_ok()
        );

        inbound.platform_message_id = "13".into();
        inbound.raw_data["message"]["message_id"] = serde_json::json!(13);
        inbound.raw_data["update_id"] = serde_json::json!(3);
        assert!(send(fixture.bot.clone(), inbound).await);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests[3].headers.contains_key("x-nyxid-user-token"));
        let rollback_bearer = requests[3].headers["x-nyxid-user-token"].to_str().unwrap();
        let rolled_back =
            jwt::verify_token(&state.jwt_keys, &state.config, rollback_bearer).unwrap();
        assert!(rolled_back.relay_guest_assignment.is_some());
        assert!(
            crate::mw::auth::ensure_relay_agent_key_active(db, &rolled_back)
                .await
                .is_ok()
        );
        assert!(
            guest_tools(
                State(state.clone()),
                bearer_headers(access_token),
                Json(GuestToolsRequest::List),
            )
            .await
            .is_err()
        );

        use crate::models::channel_guest_policy::{
            COLLECTION_NAME as POLICIES, GuestAudience, GuestDataDelivery, GuestDataOperation,
            GuestDataPolicy, GuestDataRule, GuestDataScope, GuestFields,
        };
        db.collection::<GuestDataPolicy>(POLICIES)
            .insert_one(GuestDataPolicy {
                id: fixture.bot.id.clone(),
                bot_id: fixture.bot.id.clone(),
                revision: 1,
                rules: vec![GuestDataRule {
                    source_id: "personal_records".into(),
                    collection_id: "personal_records".into(),
                    audience: GuestAudience::AllGuests,
                    scope: GuestDataScope::OwnRecords,
                    delivery: GuestDataDelivery::Private,
                    operations: [(
                        GuestDataOperation::Create,
                        GuestFields {
                            read: ["title".into()].into(),
                            write: ["title".into()].into(),
                        },
                    )]
                    .into(),
                }],
            })
            .await
            .unwrap();
        crate::test_utils::set_test_approval_preference(db, &fixture.bot.user_id, false).await;
        flags::set_platform_override(
            db,
            guest::FLAG,
            &FlagTarget::Global,
            true,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        session.start_transaction().await.unwrap();
        guest::update_activation_in_session(db, &mut session, true)
            .await
            .unwrap();
        session.commit_transaction().await.unwrap();
        let fourth = adapter
            .parse_inbound(
                br#"{
            "update_id": 4, "message": {
                "message_id": 14, "from":{"id":1234,"is_bot":false},
                "chat":{"id":1234,"type":"private"}, "text":"guest data action"
            }
        }"#,
            )
            .await
            .unwrap()
            .remove(0);
        assert!(send(fixture.bot.clone(), fourth).await);
        let requests = server.received_requests().await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&requests[4].body).unwrap();
        let access = payload["guest_access_token"].as_str().unwrap();
        let request_id = Uuid::new_v4();
        let listed = guest_http(access, serde_json::json!({"operation":"list"}))
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        let listed: serde_json::Value =
            serde_json::from_slice(&to_bytes(listed.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(listed["tools"][0]["name"], "nyxid__personal_records_create");
        assert!(listed["tools"][0]["inputSchema"].is_object());
        let create = |title: &str| {
            serde_json::json!({
                "operation":"call",
                "request_id": request_id,
                "tool_name":"nyxid__personal_records_create",
                "arguments":{"title":title},
            })
        };
        let created = guest_http(access, create("Guest profile")).await.unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let created: serde_json::Value =
            serde_json::from_slice(&to_bytes(created.into_body(), 8192).await.unwrap()).unwrap();
        assert!(
            created["record_id"]
                .as_str()
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        );
        assert_eq!(
            guest_http(access, create("Changed profile"))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN,
        );

        db.collection::<GuestDataPolicy>(POLICIES)
            .update_one(
                doc! {"bot_id": &fixture.bot.id},
                doc! {"$inc": {"revision": 1_i64}},
            )
            .await
            .unwrap();
        assert!(
            guest_tools(
                State(state.clone()),
                bearer_headers(access),
                Json(GuestToolsRequest::List),
            )
            .await
            .is_err()
        );
        flags::set_platform_override(
            db,
            guest::FLAG,
            &FlagTarget::Global,
            false,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        assert!(
            crate::mw::auth::ensure_relay_agent_key_active(db, &rolled_back)
                .await
                .is_err(),
            "a bearer from an earlier off interval must not revive"
        );
        assert!(
            crate::services::key_service::validate_api_key(db, raw_key)
                .await
                .is_ok()
        );
        crate::services::channel_routing_service::delete_conversation(
            db,
            &fixture.conversation.id,
            &fixture.bot.user_id,
        )
        .await
        .unwrap();
        assert!(
            crate::services::key_service::validate_api_key(db, raw_key)
                .await
                .is_err()
        );
        let successor = crate::services::key_service::rotate_api_key(
            db,
            &state.encryption_keys,
            &fixture.bot.user_id,
            &fixture.api_key.id,
        )
        .await
        .unwrap();
        assert!(
            crate::services::key_service::validate_api_key(db, &successor.full_key)
                .await
                .is_ok()
        );
        assert!(
            crate::services::key_service::validate_api_key(db, raw_key)
                .await
                .is_err()
        );
        db.drop().await.unwrap();
    }

    fn guest_provider_payload(
        platform: &str,
        event: u64,
        guest: u64,
        group: bool,
    ) -> serde_json::Value {
        use serde_json::json;
        match platform {
            "telegram" => json!({"update_id":event,"message":{
                "message_id":event,"from":{"id":guest,"is_bot":false},
                "chat":{"id":if group { -4321 } else { guest as i64 },
                    "type":if group { "supergroup" } else { "private" }},"text":"guest record"
            }}),
            "lark" | "feishu" => json!({
                "header":{"app_id":"cli_fixture","event_type":"im.message.receive_v1","event_id":format!("event-{event}")},
                "event":{
                    "sender":{"sender_type":"user","sender_id":{"open_id":format!("ou_{guest}")}},
                    "message":{"message_id":format!("om_{event}"),
                        "chat_id":format!("oc_{}",if group { 4321 } else { guest }),
                        "chat_type":if group { "group" } else { "p2p" },
                        "message_type":"text","content":"{\"text\":\"guest record\"}"}
                }
            }),
            "discord" => {
                let chat = if group { 4321 } else { guest + 2_000 };
                let mut payload = json!({
                    "type":2,"id":event.to_string(),"application_id":"999","token":"fixture-only-discord-handle",
                    "channel_id":chat.to_string(),"channel":{"id":chat.to_string(),"type":if group { 0 } else { 1 }},
                    "data":{"name":"guest-record"}
                });
                let user = json!({"id":guest.to_string(),"bot":false});
                if group {
                    payload["guild_id"] = json!("888");
                    payload["member"] = json!({"user":user});
                } else {
                    payload["user"] = user;
                }
                payload
            }
            _ => unreachable!("transport test fixture"),
        }
    }

    #[tokio::test]
    async fn channel_guest_relay_transports_isolate_personal_records_and_restore_legacy() {
        for platform in ["telegram", "lark", "feishu", "discord"] {
            Box::pin(check_guest_transport_record_isolation(platform)).await;
        }
    }

    async fn check_guest_transport_record_isolation(platform: &str) {
        use crate::models::channel_guest_policy::{
            COLLECTION_NAME as POLICIES, GuestAudience, GuestDataDelivery, GuestDataOperation,
            GuestDataPolicy, GuestDataRule, GuestDataScope, GuestFields,
        };
        use crate::services::{
            channel_guest_access as guest,
            channel_inbound_service::{InboundDeps, InboundSource, process_inbound_messages},
            feature_flag_service::{self as flags, FlagTarget},
            security_readiness_service::ready_test_replica,
        };
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use serde_json::{Value, json};
        use tower::ServiceExt;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

        let mut fixture = setup_reply_token_fixture("guest_relay_transport_isolation")
            .await
            .expect("isolated MongoDB is required");
        let state = &fixture.state;
        let db = &state.db;
        let bot = &mut fixture.bot;
        bot.platform = platform.into();
        bot.platform_bot_id = if matches!(platform, "lark" | "feishu") {
            "cli_fixture"
        } else {
            "999"
        }
        .into();
        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .replace_one(doc! {"_id": &bot.id}, &*bot)
            .await
            .unwrap();
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &bot.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        db.collection::<bson::Document>(CONVERSATIONS).update_one(
            doc! {"_id": &fixture.conversation.id},
            doc! {"$set":{"platform":platform,"platform_conversation_id":"*","default_agent":true}},
        ).await.unwrap();
        let server = MockServer::start().await;
        let _callback_origin =
            crate::services::resource_adapter::register_test_origin(&server.uri());
        Mock::given(path("/callback"))
            .respond_with(ResponseTemplate::new(202))
            .expect(4)
            .mount(&server)
            .await;
        db.collection::<bson::Document>(API_KEYS)
            .update_one(
                doc! {"_id": &fixture.api_key.id},
                doc! {"$set":{"callback_url":format!("{}/callback",server.uri())}},
            )
            .await
            .unwrap();
        db.collection::<GuestDataPolicy>(POLICIES)
            .insert_one(GuestDataPolicy {
                id: bot.id.clone(),
                bot_id: bot.id.clone(),
                revision: 1,
                rules: vec![GuestDataRule {
                    source_id: "personal_records".into(),
                    collection_id: "personal_records".into(),
                    audience: GuestAudience::AllGuests,
                    scope: GuestDataScope::OwnRecords,
                    delivery: GuestDataDelivery::Private,
                    operations: [
                        (
                            GuestDataOperation::Create,
                            GuestFields {
                                write: ["title".into()].into(),
                                ..Default::default()
                            },
                        ),
                        (
                            GuestDataOperation::Read,
                            GuestFields {
                                read: ["title".into()].into(),
                                ..Default::default()
                            },
                        ),
                    ]
                    .into(),
                }],
            })
            .await
            .unwrap();
        crate::test_utils::set_test_approval_preference(db, &bot.user_id, false).await;
        prepare_guest_relay_fixture(db, bot, &fixture.conversation.id).await;
        ready_test_replica(db).await;
        flags::set_platform_override(db, guest::FLAG, &FlagTarget::Global, true, &bot.user_id)
            .await
            .unwrap();
        let mut session = db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        guest::update_activation_in_session(db, &mut session, true)
            .await
            .unwrap();
        session.commit_transaction().await.unwrap();

        let adapter = resolve_adapter(platform, &state.token_exchange_cache).unwrap();
        let bot = &*bot;
        let dispatch = |event, guest, group| {
            let adapter = adapter.as_ref();
            let server = &server;
            async move {
                let payload = guest_provider_payload(platform, event, guest, group);
                let messages = adapter
                    .parse_inbound(&serde_json::to_vec(&payload).unwrap())
                    .await
                    .unwrap();
                assert_eq!(messages.len(), 1, "{platform}");
                assert!(
                    process_inbound_messages(
                        InboundSource::Webhook,
                        InboundDeps::from(state),
                        bot,
                        adapter,
                        &messages
                    )
                    .await
                    .unwrap(),
                    "{platform}"
                );
                let requests = server.received_requests().await.unwrap();
                let request = requests.last().unwrap();
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                (payload, request.headers.contains_key("x-nyxid-user-token"))
            }
        };
        let (_, router) = crate::routes::build_router_with_state(state.clone());
        let app = router.with_state(state.clone());
        let post = |payload: &Value, body: Value| {
            let token = payload["guest_access_token"].as_str().unwrap();
            let request = Request::post("/api/v1/channel-relay/guest-tools")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let app = app.clone();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let (head, body) = response.into_parts();
                let body = to_bytes(body, 8192).await.unwrap();
                (head.status, serde_json::from_slice::<Value>(&body).unwrap())
            }
        };
        let call = |tool: &str, arguments: Value| {
            json!({
                "operation":"call","request_id":Uuid::new_v4(),"tool_name":format!("nyxid__personal_records_{tool}"),"arguments":arguments
            })
        };
        let (a, a_broad) = dispatch(11, 1234, false).await;
        assert!(!a_broad, "{platform}");
        if platform == "discord" {
            assert!(a["thread_id"].is_null());
            assert!(a.get("raw_platform_data").is_none());
            let mut source =
                channel_relay_service::get_message(db, a["message_id"].as_str().unwrap())
                    .await
                    .unwrap();
            assert!(
                source
                    .thread_id
                    .as_deref()
                    .unwrap()
                    .starts_with(guest_relay::REPLY_HANDLE_PREFIX)
            );
            let sealed = bson::to_document(&source).unwrap();
            guest_relay::verify_reply_handle_record(&state.encryption_keys, &sealed)
                .await
                .unwrap();
            let opened = guest_relay::open_reply_handle(&state.encryption_keys, &source)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                opened.as_str(),
                "interaction:999:fixture-only-discord-handle"
            );
            source.id = Uuid::new_v4().to_string();
            assert!(
                guest_relay::open_reply_handle(&state.encryption_keys, &source)
                    .await
                    .is_err()
            );
        }
        let (status, created) =
            post(&a, call("create", json!({"title":"A's private record"}))).await;
        assert_eq!(status, StatusCode::OK, "{platform}: {created}");
        let id = created["record_id"].as_str().unwrap();
        let (status, owned) = post(&a, call("read", json!({"record_id":id}))).await;
        assert_eq!(status, StatusCode::OK, "{platform}: {owned}");
        assert_eq!(owned["title"], "A's private record", "{platform}");

        let (b, _) = dispatch(12, 5678, false).await;
        assert_eq!(
            post(&b, call("read", json!({"record_id":id}))).await.0,
            StatusCode::NOT_FOUND,
            "{platform}"
        );
        let (group, _) = dispatch(13, 1234, true).await;
        let (status, tools) = post(&group, json!({"operation":"list"})).await;
        assert_eq!(status, StatusCode::OK, "{platform}: {tools}");
        assert_eq!(tools["tools"], json!([]), "{platform}");
        assert_eq!(
            post(&group, call("read", json!({"record_id":id}))).await.0,
            StatusCode::FORBIDDEN,
            "{platform}"
        );

        flags::set_platform_override(db, guest::FLAG, &FlagTarget::Global, false, &bot.user_id)
            .await
            .unwrap();
        let (fresh, legacy) = dispatch(14, 1234, false).await;
        assert!(legacy, "{platform}");
        assert!(fresh.get("guest_access_token").is_none(), "{platform}");
        let fresh_reply = fresh["reply_token"].as_str().unwrap();
        assert!(
            jwt::validate_relay_reply_token(&state.jwt_keys, &state.config, fresh_reply).is_ok(),
            "{platform}"
        );
        assert_eq!(
            post(&a, json!({"operation":"list"})).await.0,
            StatusCode::FORBIDDEN,
            "{platform}"
        );
        db.drop().await.unwrap();
    }

    #[test]
    fn device_reply_guard_rejects_device_conversation() {
        assert!(is_device_reply_forbidden("telegram", "device"));
    }

    #[test]
    fn device_reply_guard_rejects_legacy_device_message_on_bot_conversation() {
        // Pre-split rows: ChannelMessage.platform == "device" while the
        // parent ChannelConversation is still Telegram/Discord/Lark/Feishu.
        // Without the original-platform check, those rows would still
        // dispatch replies through the bot adapter.
        for platform in ["telegram", "discord", "lark", "feishu"] {
            assert!(
                is_device_reply_forbidden("device", platform),
                "legacy device message must be blocked when conversation.platform == {platform}"
            );
        }
    }

    #[test]
    fn device_reply_guard_allows_pure_bot_flow() {
        // Same platform on both sides is the normal bot-chat case — must
        // NOT trip the guard.
        for platform in ["telegram", "discord", "lark", "feishu"] {
            assert!(
                !is_device_reply_forbidden(platform, platform),
                "bot reply on platform={platform} must be allowed"
            );
        }
    }

    #[test]
    fn card_support_matrix() {
        assert!(platform_supports_cards("lark"));
        assert!(platform_supports_cards("feishu"));
        assert!(!platform_supports_cards("telegram"));
        assert!(!platform_supports_cards("discord"));
        assert!(!platform_supports_cards("openclaw"));
        assert!(!platform_supports_cards(""));
    }

    fn platform_supports_cards(platform: &str) -> bool {
        let cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        resolve_adapter(platform, &cache)
            .is_ok_and(|adapter| adapter.supports_reply_metadata(&serde_json::json!({"card": {}})))
    }

    fn validate_reply_for_platform(body: &AsyncReplyBody, platform: &str) -> AppResult<()> {
        let cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        validate_reply_for_adapter(body, resolve_adapter(platform, &cache)?.as_ref())
    }

    #[test]
    fn text_only_ok_on_any_platform() {
        for platform in ["lark", "feishu", "telegram", "discord", "openclaw"] {
            assert!(
                validate_reply_for_platform(&body(Some("hello"), None), platform).is_ok(),
                "text-only should be accepted on {platform}"
            );
        }
    }

    #[test]
    fn card_only_ok_on_lark() {
        let md = serde_json::json!({ "card": { "elements": [] } });
        assert!(validate_reply_for_platform(&body(None, Some(md)), "lark").is_ok());
    }

    #[test]
    fn card_only_ok_on_feishu_with_null_text() {
        // Matches issue #306 example payload: { text: null, metadata: { card: {...} } }
        let md = serde_json::json!({ "card": { "header": {} } });
        assert!(validate_reply_for_platform(&body(None, Some(md)), "feishu").is_ok());
    }

    #[test]
    fn card_only_rejected_on_telegram() {
        let md = serde_json::json!({ "card": { "elements": [] } });
        let err = validate_reply_for_platform(&body(None, Some(md)), "telegram").unwrap_err();
        match err {
            AppError::ValidationError(msg) => {
                assert!(msg.contains("Lark/Feishu"), "unexpected message: {msg}");
                assert!(msg.contains("telegram"), "unexpected message: {msg}");
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[test]
    fn card_only_rejected_on_discord() {
        let md = serde_json::json!({ "card": { "elements": [] } });
        let err = validate_reply_for_platform(&body(None, Some(md)), "discord").unwrap_err();
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn text_and_card_ok_even_on_non_card_platform() {
        // Text is present, so card is irrelevant. This shape is legal and
        // card will silently drop on platforms that don't support it.
        let md = serde_json::json!({ "card": {} });
        assert!(validate_reply_for_platform(&body(Some("hi"), Some(md)), "telegram").is_ok());
    }

    #[test]
    fn empty_text_no_card_rejected_on_any_platform() {
        for platform in ["lark", "feishu", "telegram", "discord"] {
            let err = validate_reply_for_platform(&body(Some(""), None), platform).unwrap_err();
            assert!(
                matches!(err, AppError::ValidationError(_)),
                "expected ValidationError on {platform}"
            );
        }
    }

    #[test]
    fn no_text_no_card_rejected_on_any_platform() {
        for platform in ["lark", "feishu", "telegram", "discord"] {
            let err = validate_reply_for_platform(&body(None, None), platform).unwrap_err();
            assert!(matches!(err, AppError::ValidationError(_)));
        }
    }

    #[test]
    fn metadata_without_card_rejected() {
        // Other metadata keys (e.g. thread ids injected by the handler)
        // must not count as content.
        let md = serde_json::json!({ "message_thread_id": 42 });
        let err = validate_reply_for_platform(&body(None, Some(md)), "lark").unwrap_err();
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    async fn body_thread_reply_never_falls_through(platform: &'static str, content: &str) {
        let mut f = setup_reply_token_fixture("body_thread_reply")
            .await
            .expect("MongoDB on 27022");
        f.bot.platform = platform.into();
        f.conversation.platform = platform.into();
        f.message.platform = platform.into();
        f.state
            .db
            .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .replace_one(doc! {"_id":&f.bot.id}, &f.bot)
            .await
            .unwrap();
        f.state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .replace_one(doc! {"_id":&f.conversation.id}, &f.conversation)
            .await
            .unwrap();
        f.state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .replace_one(doc! {"_id":&f.message.id}, &f.message)
            .await
            .unwrap();
        let adapter = std::sync::Arc::new(RecordingSendAdapter {
            edit_platform: Some(platform),
            persists_attempt: platform == "aurinko",
            media: true,
            ..Default::default()
        });
        TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .insert(f.bot.id.clone(), adapter.clone());
        let token = valid_reply_token(&f);
        let headers = bearer_headers(&token);
        let mut request = reply_request(&f.message.id);
        request.thread_reply = true;
        match content {
            "empty" => request.reply.text = None,
            "card" => {
                request.reply.text = None;
                request.reply.metadata = Some(serde_json::json!({"card":{}}));
            }
            "media" => {
                // A rejected target must precede even parsing/fetching this URL.
                request.reply.attachments = serde_json::from_value(serde_json::json!([{
                    "kind":"image", "source":{"type":"url","url":"https://unreachable.invalid/image.png"}
                }])).unwrap();
            }
            _ => {}
        }
        let error = async_reply(
            State(f.state.clone()),
            headers,
            OptionalAuthUser(None),
            Json(request),
        )
        .await
        .unwrap_err();
        if matches!(content, "empty" | "card") && platform != "lark" {
            assert!(matches!(error, AppError::ValidationError(_)), "{error:?}");
        } else {
            assert!(
                matches!(error,AppError::Conflict(ref code) if code == "thread_target_unavailable"),
                "{error:?}"
            );
        }
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>(REPLY_TOKEN_USES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>("channel_reply_deliveries")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        TEST_REPLY_ADAPTERS.lock().unwrap().remove(&f.bot.id);
        f.state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn body_thread_reply_durable_attempt_adapter_cannot_send_without_target() {
        Box::pin(body_thread_reply_never_falls_through("aurinko", "text")).await;
    }
    #[tokio::test]
    async fn body_thread_reply_missing_target_precedes_media_materialization() {
        Box::pin(body_thread_reply_never_falls_through("telegram", "media")).await;
    }
    #[tokio::test]
    async fn body_thread_reply_empty_or_unsupported_card_never_sends_or_consumes() {
        for platform in ["aurinko", "telegram"] {
            for content in ["empty", "card"] {
                Box::pin(body_thread_reply_never_falls_through(platform, content)).await;
            }
        }
    }
    #[tokio::test]
    async fn thread_preflight_health_requires_verified_claims_bound_to_retained_message() {
        Box::pin(async {
            let f = setup_reply_token_fixture("thread_preflight_claims")
                .await
                .expect("MongoDB on 27022");
            f.state
                .db
                .collection::<bson::Document>(CONVERSATIONS)
                .update_one(
                    doc! {"_id":&f.conversation.id},
                    doc! {"$set":{"is_active":false}},
                )
                .await
                .unwrap();
            let before = f
                .state
                .db
                .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
                .find_one(doc! {"_id":&f.bot.id})
                .await
                .unwrap()
                .unwrap();
            for mismatch in [
                "signature",
                "inbound",
                "conversation",
                "platform",
                "key",
                "none",
            ] {
                let mut claims = valid_reply_claims(&f);
                match mismatch {
                    "inbound" => claims.inbound_message_id = Uuid::new_v4().to_string(),
                    "conversation" => claims.conversation_id = Uuid::new_v4().to_string(),
                    "platform" => claims.platform = "lark".into(),
                    "key" => claims.api_key_id = Uuid::new_v4().to_string(),
                    _ => {}
                }
                let mut token = encode_reply_claims(&f.state, &claims);
                if mismatch == "signature" {
                    token.truncate(token.rfind('.').unwrap() + 1);
                    token.push_str("invalid-signature");
                }
                let mut request = reply_request(&f.message.id);
                request.thread_reply = true;
                let failure = resolve_reply_request_context_classified(
                    &f.state,
                    &bearer_headers(&token),
                    None,
                    &request,
                )
                .await
                .unwrap_err();
                assert_eq!(failure.reply_claims.is_some(), mismatch != "signature");
                record_thread_preflight_failure(&f.state, None, &f.message.id, &failure).await;
                let bot = f
                    .state
                    .db
                    .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
                    .find_one(doc! {"_id":&f.bot.id})
                    .await
                    .unwrap()
                    .unwrap();
                let audits = f
                    .state
                    .db
                    .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                    .count_documents(doc! {"event_type":"nyxbot_thread_reply_failed"})
                    .await
                    .unwrap();
                if mismatch == "none" {
                    assert_eq!(audits, 1);
                    let current = channel_bot_service::get_bot(&f.state.db, &f.bot.id)
                        .await
                        .unwrap();
                    assert_eq!(
                        current
                            .diagnostics
                            .last_outbound_error
                            .unwrap()
                            .thread_reason
                            .as_deref(),
                        Some("thread_target_rejected")
                    );
                } else {
                    assert_eq!(bot, before, "unbound capability changed bot: {mismatch}");
                    assert_eq!(
                        audits, 0,
                        "unbound capability wrote failure audit: {mismatch}"
                    );
                }
            }
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>(REPLY_TOKEN_USES)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
            f.state.db.drop().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn thread_reply_claims_expiring_during_preparation_cannot_create_use_or_record_health() {
        Box::pin(async {
            let f = setup_reply_token_fixture("thread_claims_expiry")
                .await
                .expect("MongoDB on 27022");
            let mut request = reply_request(&f.message.id);
            request.thread_reply = true;
            let mut context =
                resolve_reply_token_context(&f.state, &valid_reply_token(&f), &request)
                    .await
                    .unwrap();
            let mut validated = context.reply_claims.take().unwrap();
            assert!(thread_reply_token_use(&validated.0).is_ok());
            // Model preparation crossing both expiry and the skew allowance.
            validated.0.exp = Utc::now().timestamp() - REPLY_TOKEN_USE_TTL_BUFFER_SECS;
            assert!(matches!(
                thread_reply_token_use(&validated.0),
                Err(AppError::TokenExpired)
            ));
            let failure = ReplyContextError {
                error: AppError::ChannelConversationNotAddressable,
                class: ReplyFailure::Target,
                reply_claims: Some(validated),
            };
            record_thread_preflight_failure(&f.state, None, &f.message.id, &failure).await;
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>(REPLY_TOKEN_USES)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                    .count_documents(doc! {"event_type":"nyxbot_thread_reply_failed"})
                    .await
                    .unwrap(),
                0
            );
            assert!(
                channel_bot_service::get_bot(&f.state.db, &f.bot.id)
                    .await
                    .unwrap()
                    .diagnostics
                    .last_outbound_error
                    .is_none()
            );
            f.state.db.drop().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn ordinary_reply_materializes_media_before_platform_secret_preparation() {
        Box::pin(async {
            let mut f = setup_reply_token_fixture("ordinary_media_order").await.expect("MongoDB on 27022");
            f.bot.credential_source = "platform".into();
            let adapter = RecordingSendAdapter { media: true, ..Default::default() };
            assert!(crate::services::channel_managed::build_verify_secrets(
                &f.state.db, &f.state.encryption_keys, &adapter, &f.bot).await.is_err());
            let mut request = reply_request(&f.message.id);
            request.reply.attachments = serde_json::from_value(serde_json::json!([{
                "kind":"image", "source":{"type":"base64","data":"invalid-base64"}
            }])).unwrap();
            let context = ReplyRequestContext {
                original: f.message.clone(), conversation: f.conversation.clone(),
                attributed_api_key_id: f.api_key.id.clone(), validated_bot: Some(f.bot.clone()),
                reply_claims: None,
            };
            let error = deliver_reply(&f.state, &HeaderMap::new(), context, request, &adapter, None).await.unwrap_err();
            assert!(matches!(error, AppError::ValidationError(ref message) if message == "Attachment data must be valid base64"));
            assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            f.state.db.drop().await.unwrap();
        }).await;
    }

    #[tokio::test]
    async fn reply_token_context_rejects_mismatched_message_id() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_message_mismatch").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let other_message = ChannelMessage {
            text_completeness: None,
            effective_attachment_filenames: Vec::new(),
            guest_transport_audience: None,
            guest_transport_shared_room_verified: false,
            guest_relay: None,
            hosted_guest_selector_unavailable: false,
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            duplicate_of_media_key: None,
            original_message: None,
            meta_authority: None,
            nyxbot_admission: None,
            thread_context: None,
            activity: None,
            platform_send: None,
            attachments: vec![],
            id: Uuid::new_v4().to_string(),
            platform_message_id: Some("msg_456".to_string()),
            created_at: Utc::now(),
            ..fixture.message.clone()
        };
        db.collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .insert_one(&other_message)
            .await
            .unwrap();

        let token = valid_reply_token(&fixture);
        let err =
            resolve_reply_token_context(&fixture.state, &token, &reply_request(&other_message.id))
                .await
                .unwrap_err();

        assert!(matches!(err, AppError::Unauthorized(msg) if msg.contains("message_id mismatch")));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_mismatched_conversation_id() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_conversation_mismatch").await
        else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let token = jwt::generate_relay_reply_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &fixture.api_key.id,
            &Uuid::new_v4().to_string(),
            &fixture.message.id,
            &fixture.conversation.platform,
        )
        .unwrap();

        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, AppError::Unauthorized(msg) if msg.contains("conversation mismatch"))
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_expired_token() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_expired").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let now = Utc::now().timestamp();
        // Push well past the clock-skew tolerance so the token is unambiguously expired.
        let claims = jwt::RelayReplyClaims {
            exp: now - 120,
            iat: now - 130,
            ..valid_reply_claims(&fixture)
        };
        let token = encode_reply_claims(&fixture.state, &claims);

        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::TokenExpired));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_inactive_api_key() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_inactive_api_key").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        db.collection::<ApiKey>(API_KEYS)
            .update_one(
                doc! { "_id": &fixture.api_key.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        let token = valid_reply_token(&fixture);
        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::Unauthorized(msg) if msg.contains("inactive")));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_inactive_bot() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_inactive_bot").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &fixture.bot.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        let token = valid_reply_token(&fixture);
        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::ChannelBotInactive(_)));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn telegram_new_reply_token_rejects_suspended_bot() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_suspended_bot").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &fixture.bot.id },
                doc! { "$set": { "status": "suspended", "platform": "telegram-new" } },
            )
            .await
            .unwrap();

        let token = valid_reply_token(&fixture);
        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::ChannelBotInactive(_)));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_reused_jti() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_reused_jti").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let token = valid_reply_token(&fixture);
        insert_reply_token_use(
            &fixture,
            &jwt::validate_relay_reply_token(
                &fixture.state.jwt_keys,
                &fixture.state.config,
                &token,
            )
            .unwrap(),
        )
        .await;

        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::Unauthorized(msg) if msg.contains("already used")));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_platform_mismatch() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_platform_mismatch").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let token = jwt::generate_relay_reply_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &fixture.api_key.id,
            &fixture.conversation.id,
            &fixture.message.id,
            "discord",
        )
        .unwrap();

        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::Unauthorized(msg) if msg.contains("platform mismatch")));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_message_conversation_bound_to_other_bot() {
        let Some(fixture) =
            setup_reply_token_fixture("reply_token_lark_conversation_bot_mismatch").await
        else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();
        let now = Utc::now();
        let other_bot = ChannelBot {
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            id: Uuid::new_v4().to_string(),
            user_id: fixture.bot.user_id.clone(),
            platform: "lark".to_string(),
            label: "Aevatar2".to_string(),
            credential_source: "user".to_string(),
            connection_id: None,
            poll_cursor: None,
            poll_lease_until: None,
            last_polled_at: None,
            poll_backoff_until: None,
            poll_error_count: 0,
            last_poll_notice: None,
            error: None,
            credential_continuity: None,
            secret_context_versions: Default::default(),
            registration_pin_encrypted: None,
            webhook_secret_encrypted: None,
            managed_setup: None,
            bot_token_encrypted: fixture.bot.bot_token_encrypted.clone(),
            platform_bot_id: "cli_aab1d48eadb8ded3".to_string(),
            platform_bot_username: "lark_bot".to_string(),
            webhook_registered: true,
            webhook_secret_hash: "secret".to_string(),
            app_id: Some("cli_aab1d48eadb8ded3".to_string()),
            app_secret_encrypted: None,
            lark_verification_token_encrypted: None,
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "active".to_string(),
            is_active: true,
            created_at: now,
            updated_at: now,
        };

        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(&other_bot)
            .await
            .unwrap();
        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &fixture.bot.id },
                doc! { "$set": {
                    "platform": "lark",
                    "platform_bot_id": "cli_aab147d27238deed",
                } },
            )
            .await
            .unwrap();
        db.collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": {
                    "platform": "lark",
                    "channel_bot_id": &other_bot.id,
                } },
            )
            .await
            .unwrap();
        db.collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &fixture.message.id },
                doc! { "$set": { "platform": "lark" } },
            )
            .await
            .unwrap();

        let token = jwt::generate_relay_reply_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &fixture.api_key.id,
            &fixture.conversation.id,
            &fixture.message.id,
            "lark",
        )
        .unwrap();

        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::Conflict(msg) if msg.contains("bot scope")));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_rejects_device_conversation() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_device_guard").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        db.collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": { "platform": "device" } },
            )
            .await
            .unwrap();

        let token = jwt::generate_relay_reply_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &fixture.api_key.id,
            &fixture.conversation.id,
            &fixture.message.id,
            "device",
        )
        .unwrap();

        let err = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::DeviceChannelReplyNotAllowed));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn legacy_relay_preflight_failure_preserves_the_reply_token_for_one_send() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let fixture = setup_reply_token_fixture("legacy_reply_preflight")
            .await
            .expect("isolated MongoDB is required");
        let state = &fixture.state;
        let db = &state.db;
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &fixture.bot.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&fixture.message.id},
                doc! {"$set":{"platform_conversation_id":"1234"}},
            )
            .await
            .unwrap();
        let server = MockServer::start().await;
        Mock::given(path("/botbot-token/sendMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok":true,"result":{"message_id":78},
            })))
            .expect(1)
            .mount(&server)
            .await;
        let adapter =
            crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(
                &server.uri(),
            );
        let claims = valid_reply_claims(&fixture);
        let token = encode_reply_claims(state, &claims);
        let headers = bearer_headers(&token);
        let request = reply_request(&fixture.message.id);
        let mut context = resolve_reply_token_context(state, &token, &request)
            .await
            .unwrap();
        context.validated_bot.as_mut().unwrap().bot_token_encrypted = vec![];
        assert!(
            deliver_async_reply(state, &headers, context, request, &adapter)
                .await
                .is_err()
        );
        assert!(
            !reply_token_has_been_consumed(state, &claims.jti)
                .await
                .unwrap()
        );

        let response = async_reply_with_test_adapter(
            state,
            &headers,
            reply_request(&fixture.message.id),
            &adapter,
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.platform_message_id.as_deref(), Some("78"));
        assert!(
            reply_token_has_been_consumed(state, &claims.jti)
                .await
                .unwrap()
        );
        assert!(
            async_reply_with_test_adapter(
                state,
                &headers,
                reply_request(&fixture.message.id),
                &adapter,
            )
            .await
            .is_err()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_context_leaves_jti_available_until_dispatch() {
        let Some(fixture) = setup_reply_token_fixture("reply_token_happy_path").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let token = valid_reply_token(&fixture);
        let ctx = resolve_reply_token_context(
            &fixture.state,
            &token,
            &reply_request(&fixture.message.id),
        )
        .await
        .unwrap();

        assert_eq!(ctx.original.id, fixture.message.id);
        assert_eq!(ctx.conversation.id, fixture.conversation.id);
        assert_eq!(ctx.attributed_api_key_id, fixture.api_key.id);
        assert_eq!(
            ctx.validated_bot.as_ref().map(|bot| bot.id.as_str()),
            Some(fixture.bot.id.as_str())
        );

        let consumed = db
            .collection::<ReplyTokenUse>(REPLY_TOKEN_USES)
            .count_documents(doc! { "api_key_id": &fixture.api_key.id, "conversation_id": &fixture.conversation.id })
            .await
            .unwrap();
        assert_eq!(consumed, 0);

        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn update_reply_token_context_happy_path_no_jti_consumption() {
        let Some(fixture) = setup_reply_token_fixture("update_reply_token_happy_path").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let claims = valid_reply_claims(&fixture);
        let token = encode_reply_claims(&fixture.state, &claims);
        let count_before = insert_reply_token_use(&fixture, &claims).await;

        let ctx = resolve_edit_request_context(
            &fixture.state,
            &bearer_headers(&token),
            None,
            &update_reply_request(
                fixture
                    .outbound_message
                    .platform_message_id
                    .as_deref()
                    .expect("outbound platform message id"),
            ),
        )
        .await
        .unwrap();

        assert_eq!(ctx.outbound.id, fixture.outbound_message.id);
        assert_eq!(ctx.conversation.id, fixture.conversation.id);
        assert_eq!(ctx.bot.id, fixture.bot.id);
        assert_eq!(ctx.attributed_api_key_id, fixture.api_key.id);

        let count_after = db
            .collection::<ReplyTokenUse>(REPLY_TOKEN_USES)
            .count_documents(doc! {})
            .await
            .unwrap();
        assert_eq!(count_after as usize, count_before + 1);

        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn update_reply_token_context_rejects_unused_jti() {
        let Some(fixture) = setup_reply_token_fixture("update_reply_token_unused_jti").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let claims = valid_reply_claims(&fixture);
        let token = encode_reply_claims(&fixture.state, &claims);
        let err = resolve_edit_request_context(
            &fixture.state,
            &bearer_headers(&token),
            None,
            &update_reply_request(
                fixture
                    .outbound_message
                    .platform_message_id
                    .as_deref()
                    .expect("outbound platform message id"),
            ),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, AppError::Unauthorized(msg) if msg.contains("must be used to send before it can edit"))
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn update_reply_rejects_mismatched_inbound_id() {
        let Some(fixture) = setup_reply_token_fixture("update_reply_inbound_mismatch").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let claims = jwt::RelayReplyClaims {
            inbound_message_id: Uuid::new_v4().to_string(),
            ..valid_reply_claims(&fixture)
        };
        let token = encode_reply_claims(&fixture.state, &claims);
        insert_reply_token_use(&fixture, &claims).await;

        let err = resolve_edit_request_context(
            &fixture.state,
            &bearer_headers(&token),
            None,
            &update_reply_request(
                fixture
                    .outbound_message
                    .platform_message_id
                    .as_deref()
                    .expect("outbound platform message id"),
            ),
        )
        .await
        .unwrap_err();

        // Rows outside the token's inbound anchor are not-found-shaped.
        assert!(
            matches!(err, AppError::NotFound(msg) if msg.contains("Outbound message not found"))
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn update_reply_rejects_device_conversation() {
        let Some(fixture) = setup_reply_token_fixture("update_reply_device_guard").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        db.collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": { "platform": "device" } },
            )
            .await
            .unwrap();

        let err = update_reply(
            State(fixture.state.clone()),
            HeaderMap::new(),
            OptionalAuthUser(Some(api_key_auth_user(&fixture.api_key))),
            Json(update_reply_request(
                fixture
                    .outbound_message
                    .platform_message_id
                    .as_deref()
                    .expect("outbound platform message id"),
            )),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::DeviceChannelReplyNotAllowed));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn update_reply_returns_501_on_whatsapp() {
        let cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        let adapter = resolve_adapter("whatsapp", &cache).expect("whatsapp adapter");

        let err = adapter
            .edit_reply(
                &reqwest::Client::new(),
                &"bot-token".into(),
                "chat",
                "platform-msg-id",
                &OutboundEdit {
                    text: Some("hello".to_string()),
                    metadata: None,
                },
            )
            .await
            .unwrap_err();

        assert!(matches!(err, AppError::ChannelPlatformEditUnsupported));
    }

    #[tokio::test]
    async fn update_reply_returns_404_on_unknown_platform_message_id() {
        let Some(fixture) = setup_reply_token_fixture("update_reply_unknown_msg").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();
        let auth_user = api_key_auth_user(&fixture.api_key);

        let err = resolve_edit_request_context(
            &fixture.state,
            &HeaderMap::new(),
            Some(&auth_user),
            &update_reply_request("missing_platform_message"),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, AppError::NotFound(msg) if msg.contains("Outbound message not found"))
        );
        db.drop().await.unwrap();
    }

    /// Replaces the fixture reply with another chat's colliding reply followed
    /// by the fixture reply, so natural order returns the wrong row first.
    async fn insert_colliding_reply_first(
        fixture: &ReplyTokenFixture,
        reply_to_message_id: Option<String>,
    ) -> ChannelMessage {
        let messages = fixture
            .state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME);
        messages
            .delete_one(doc! { "_id": &fixture.outbound_message.id })
            .await
            .unwrap();
        let colliding = ChannelMessage {
            text_completeness: None,
            effective_attachment_filenames: Vec::new(),
            guest_transport_audience: None,
            guest_transport_shared_room_verified: false,
            guest_relay: None,
            hosted_guest_selector_unavailable: false,
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            duplicate_of_media_key: None,
            original_message: None,
            id: Uuid::new_v4().to_string(),
            platform_conversation_id: Some("chat_a".into()),
            reply_to_message_id,
            ..fixture.outbound_message.clone()
        };
        messages.insert_one(&colliding).await.unwrap();
        messages
            .insert_one(&fixture.outbound_message)
            .await
            .unwrap();
        colliding
    }

    #[tokio::test]
    async fn api_key_edit_never_retargets_another_chats_colliding_reply() {
        let Some(fixture) = setup_reply_token_fixture("edit_colliding_reply").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        // Telegram numbers messages per chat: customer A's earlier reply in
        // chat_a shares the ID of customer B's reply in chat_123.
        insert_colliding_reply_first(&fixture, None).await;
        let auth = api_key_auth_user(&fixture.api_key);
        let platform_message_id = "platform_reply_123";

        let unpinned = resolve_edit_request_context(
            &fixture.state,
            &HeaderMap::new(),
            Some(&auth),
            &update_reply_request(platform_message_id),
        )
        .await
        .unwrap_err();
        assert!(matches!(unpinned, AppError::Conflict(_)));

        let request = UpdateReplyRequest {
            outbound_message_id: Some(fixture.outbound_message.id.clone()),
            reply: body(Some("Updated digest"), None),
            ..update_reply_request(platform_message_id)
        };
        let context =
            resolve_edit_request_context(&fixture.state, &HeaderMap::new(), Some(&auth), &request)
                .await
                .unwrap();
        let adapter = RecordingSendAdapter {
            edit_platform: Some("telegram"),
            ..Default::default()
        };
        let response = edit_resolved_reply(
            &fixture.state,
            &HeaderMap::new(),
            context,
            request,
            &adapter,
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.upstream_message_id, platform_message_id);
        assert_eq!(
            *adapter.edit_calls.lock().unwrap(),
            vec![("chat_123".into(), platform_message_id.into())]
        );
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn reply_token_edit_resolves_its_anchor_despite_colliding_replies() {
        let Some(fixture) = setup_reply_token_fixture("token_edit_colliding_reply").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        insert_colliding_reply_first(&fixture, Some(Uuid::new_v4().to_string())).await;
        let claims = valid_reply_claims(&fixture);
        insert_reply_token_use(&fixture, &claims).await;

        let context = resolve_edit_request_context(
            &fixture.state,
            &bearer_headers(&encode_reply_claims(&fixture.state, &claims)),
            None,
            &update_reply_request("platform_reply_123"),
        )
        .await
        .unwrap();
        assert_eq!(context.outbound.id, fixture.outbound_message.id);
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn api_key_telegram_edit_requires_outbound_message_id() {
        let Some(fixture) = setup_reply_token_fixture("telegram_edit_requires_pin").await else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        // The only matching row may be another chat's reply once the intended
        // row has expired, so a unique unpinned match is still not enough.
        let err = update_reply(
            State(fixture.state.clone()),
            HeaderMap::new(),
            OptionalAuthUser(Some(api_key_auth_user(&fixture.api_key))),
            Json(update_reply_request("platform_reply_123")),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, AppError::ValidationError(msg) if msg.contains("outbound_message_id is required"))
        );
        fixture.state.db.drop().await.unwrap();
    }

    #[test]
    fn only_telegram_message_ids_are_chat_scoped() {
        let cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        for (platform, chat_scoped) in [
            ("telegram", true),
            ("telegram-new", true),
            ("discord", false),
            ("slack", false),
            ("lark", false),
            ("feishu", false),
            ("whatsapp", false),
        ] {
            let adapter = resolve_adapter(platform, &cache).expect("registered adapter");
            assert_eq!(
                adapter.message_ids_are_chat_scoped(),
                chat_scoped,
                "{platform}"
            );
        }
    }

    #[test]
    fn extract_bearer_token_returns_none_for_missing_header() {
        let headers = HeaderMap::new();
        assert!(extract_bearer_token(&headers).unwrap().is_none());
    }

    #[test]
    fn extract_bearer_token_extracts_value() {
        let headers = bearer_headers("my-jwt-token");
        assert_eq!(
            extract_bearer_token(&headers).unwrap().as_deref(),
            Some("my-jwt-token")
        );
    }

    #[test]
    fn token_targets_reply_audience_detects_relay_audience() {
        let claims = serde_json::json!({
            "aud": jwt::RELAY_REPLY_AUDIENCE,
            "iss": "nyxid",
            "exp": 9999999999i64,
            "iat": 1000000000i64,
        });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        let fake_token = format!("eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.{payload}.fake_sig");
        assert!(token_targets_reply_audience(&fake_token));
    }

    #[test]
    fn token_targets_reply_audience_rejects_non_relay() {
        assert!(!token_targets_reply_audience("not-a-jwt"));
        let claims = serde_json::json!({"aud": "other-audience"});
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        let fake_token = format!("eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.{payload}.fake_sig");
        assert!(!token_targets_reply_audience(&fake_token));
    }

    #[tokio::test]
    async fn list_messages_requires_api_key_auth() {
        let Some(fixture) = setup_reply_token_fixture("relay_ext_list_msg_no_key").await else {
            eprintln!("skipping channel_relay test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let mut auth = api_key_auth_user(&fixture.api_key);
        auth.api_key_id = None;

        let err = list_messages(
            State(fixture.state),
            auth,
            Path(fixture.conversation.id.clone()),
            Query(ListMessagesQuery {
                page: 1,
                per_page: 50,
            }),
        )
        .await
        .expect_err("should require API key");

        assert!(matches!(err, AppError::Forbidden(_)));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn resolve_sender_requires_api_key_auth() {
        let Some(fixture) = setup_reply_token_fixture("relay_ext_resolve_no_key").await else {
            eprintln!("skipping channel_relay test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let mut auth = api_key_auth_user(&fixture.api_key);
        auth.api_key_id = None;

        let err = resolve_sender(
            State(fixture.state),
            auth,
            Query(ResolveSenderQuery {
                platform: "telegram".to_string(),
                platform_id: "12345".to_string(),
            }),
        )
        .await
        .expect_err("should require API key");

        assert!(matches!(err, AppError::Forbidden(_)));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn resolve_sender_validates_empty_params() {
        let Some(fixture) = setup_reply_token_fixture("relay_ext_resolve_empty").await else {
            eprintln!("skipping channel_relay test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();

        let err = resolve_sender(
            State(fixture.state),
            api_key_auth_user(&fixture.api_key),
            Query(ResolveSenderQuery {
                platform: String::new(),
                platform_id: "12345".to_string(),
            }),
        )
        .await
        .expect_err("should reject empty platform");

        assert!(matches!(err, AppError::ValidationError(_)));
        db.drop().await.unwrap();
    }

    async fn pinned_edit(
        state: &AppState,
        auth: Option<AuthUser>,
        platform_message_id: &str,
        outbound_message_id: &str,
    ) -> AppResult<Json<UpdateReplyResponse>> {
        update_reply(
            State(state.clone()),
            HeaderMap::new(),
            OptionalAuthUser(auth),
            Json(UpdateReplyRequest {
                outbound_message_id: Some(outbound_message_id.to_string()),
                ..update_reply_request(platform_message_id)
            }),
        )
        .await
    }

    #[tokio::test]
    async fn update_reply_rate_limits_per_outbound_message() {
        let Some(fixture) = setup_reply_token_fixture("update_reply_outbound_rate_limit").await
        else {
            eprintln!("skipping channel_relay reply-token test: no local MongoDB available");
            return;
        };
        let db = fixture.state.db.clone();
        // Use a platform with no edit API so no request can make an external call.
        for (collection, id) in [
            (crate::models::channel_bot::COLLECTION_NAME, &fixture.bot.id),
            (CONVERSATIONS, &fixture.conversation.id),
            (
                crate::models::channel_message::COLLECTION_NAME,
                &fixture.outbound_message.id,
            ),
        ] {
            db.collection::<bson::Document>(collection)
                .update_one(
                    doc! { "_id": id },
                    doc! { "$set": { "platform": "whatsapp" } },
                )
                .await
                .unwrap();
        }
        // Another chat's reply shares the platform message ID, not the bucket.
        let sibling = ChannelMessage {
            text_completeness: None,
            effective_attachment_filenames: Vec::new(),
            guest_transport_audience: None,
            guest_transport_shared_room_verified: false,
            guest_relay: None,
            hosted_guest_selector_unavailable: false,
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            duplicate_of_media_key: None,
            original_message: None,
            id: Uuid::new_v4().to_string(),
            platform: "whatsapp".into(),
            platform_conversation_id: Some("chat_a".into()),
            ..fixture.outbound_message.clone()
        };
        db.collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .insert_one(&sibling)
            .await
            .unwrap();

        let mut state = fixture.state.clone();
        state.per_message_edit_limiter =
            std::sync::Arc::new(crate::mw::rate_limit::PerMessageEditRateLimiter::new(1, 1));
        let platform_message_id = "platform_reply_123";
        let target = fixture.outbound_message.id.as_str();
        let auth = || Some(api_key_auth_user(&fixture.api_key));

        // Unauthenticated floods cannot drain an outbound row's bucket.
        let anonymous = pinned_edit(&state, None, platform_message_id, target).await;
        assert!(matches!(anonymous, Err(AppError::Unauthorized(_))));
        let first = pinned_edit(&state, auth(), platform_message_id, target).await;
        assert!(matches!(
            first,
            Err(AppError::ChannelPlatformEditUnsupported)
        ));
        let second = pinned_edit(&state, auth(), platform_message_id, target).await;
        assert!(matches!(second, Err(AppError::RateLimited)));
        let sibling_edit = pinned_edit(&state, auth(), platform_message_id, &sibling.id).await;
        assert!(matches!(
            sibling_edit,
            Err(AppError::ChannelPlatformEditUnsupported)
        ));

        db.drop().await.unwrap();
    }

    fn media_body() -> AsyncReplyBody {
        AsyncReplyBody {
            text: None,
            metadata: None,
            attachments: vec![crate::services::channel_platform::OutboundAttachment {
                kind: crate::services::channel_platform::MediaKind::File,
                source: crate::services::channel_platform::OutboundMediaSource::Base64 {
                    data: "ZG9jdW1lbnQ=".into(),
                },
                filename: Some("private-name.pdf".into()),
                mime_type: Some("application/pdf".into()),
                caption: Some("private caption".into()),
            }],
        }
    }

    #[tokio::test]
    async fn channel_telegram_photo_fallback_reply_exposes_and_persists_actual_kind() {
        use tower::ServiceExt;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let fixture = setup_reply_token_fixture("channel_document_fallback")
            .await
            .expect("MongoDB required");
        let server = MockServer::start().await;
        Mock::given(path("/botbot-token/sendPhoto"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({"ok":false,"error_code":400,"description":"PHOTO_INVALID_DIMENSIONS"})))
            .expect(1).mount(&server).await;
        Mock::given(path("/botbot-token/sendDocument"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok":true,"result":{"message_id":42}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        TEST_REPLY_ADAPTERS.lock().unwrap().insert(
            fixture.bot.id.clone(),
            std::sync::Arc::new(RecordingSendAdapter {
                telegram_base: Some(server.uri()),
                media: true,
                ..Default::default()
            }),
        );
        let request = serde_json::json!({"message_id":fixture.message.id,"reply":{"attachments":[{
            "kind":"image", "source":{"type":"base64","data":"aW1hZ2U="}, "mime_type":"image/png"
        }]}});
        let app = axum::Router::new()
            .route(
                "/api/v1/channel-relay/reply",
                axum::routing::post(async_reply),
            )
            .with_state(fixture.state.clone());
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/channel-relay/reply")
                    .header("content-type", "application/json")
                    .header(
                        "authorization",
                        format!("Bearer {}", valid_reply_token(&fixture)),
                    )
                    .body(axum::body::Body::from(request.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["delivered_as"], serde_json::json!(["file"]));
        let row = channel_relay_service::get_message(
            &fixture.state.db,
            response["message_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(row.content_type, "file");
        assert!(row.attachments.is_empty());
        TEST_REPLY_ADAPTERS.lock().unwrap().remove(&fixture.bot.id);
        server.verify().await;
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn x_async_reply_suspends_on_billing_failure_but_not_transient_provider_failure() {
        for billing_error in [true, false] {
            let mut fixture = setup_reply_token_fixture("x_reply_billing_failure")
                .await
                .expect("MongoDB required");
            fixture.bot.platform = "x".into();
            fixture.bot.webhook_registered = false;
            fixture.conversation.platform = "x".into();
            fixture.message.platform = "x".into();
            fixture
                .state
                .db
                .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
                .replace_one(doc! {"_id": &fixture.bot.id}, &fixture.bot)
                .await
                .unwrap();
            let adapter = RecordingSendAdapter {
                media: true,
                edit_platform: Some("x"),
                billing_error,
                fail: std::sync::atomic::AtomicBool::new(true),
                ..Default::default()
            };
            let context = ReplyRequestContext {
                original: fixture.message.clone(),
                conversation: fixture.conversation.clone(),
                attributed_api_key_id: fixture.api_key.id.clone(),
                validated_bot: Some(fixture.bot.clone()),
                reply_claims: None,
            };
            let result = deliver_async_reply(
                &fixture.state,
                &HeaderMap::new(),
                context,
                AsyncReplyRequest {
                    thread_reply: false,
                    message_id: fixture.message.id.clone(),
                    reply: body(Some("reply"), None),
                },
                &adapter,
            )
            .await;
            if billing_error {
                assert!(matches!(result, Err(AppError::InsufficientCredits)));
            } else {
                assert!(matches!(result, Err(AppError::ChannelPlatformError(_))));
            }
            assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            let current = channel_bot_service::get_bot(&fixture.state.db, &fixture.bot.id)
                .await
                .unwrap();
            assert_eq!(
                current.status,
                if billing_error { "failed" } else { "active" }
            );
            fixture.state.db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn channel_media_relay_send_reply_and_idempotency_store_no_content() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_media_send").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        enable_initiated(&mut fixture).await;
        let adapter = RecordingSendAdapter {
            media: true,
            ..Default::default()
        };
        let auth = api_key_auth_user(&fixture.api_key);
        let request = || SendMessageRequest {
            conversation_id: fixture.conversation.id.clone(),
            message: media_body(),
            idempotency_key: Some("media".into()),
        };
        let sent = send_with_adapter(&fixture, &auth, request(), &adapter)
            .await
            .unwrap();
        let replay = send_with_adapter(&fixture, &auth, request(), &adapter)
            .await
            .unwrap();
        assert_eq!(sent.message_id, replay.message_id);
        let mut changed = request();
        changed.message.attachments[0].caption = Some("different".into());
        assert!(matches!(
            send_with_adapter(&fixture, &auth, changed, &adapter).await,
            Err(AppError::Conflict(_))
        ));
        let body = AsyncReplyRequest {
            thread_reply: false,
            message_id: fixture.message.id.clone(),
            reply: media_body(),
        };
        let context = resolve_api_key_reply_context(&fixture.state, &auth, &body)
            .await
            .unwrap();
        let reply = deliver_async_reply(&fixture.state, &HeaderMap::new(), context, body, &adapter)
            .await
            .unwrap()
            .0;
        assert_eq!(
            *adapter.recorded_media.lock().unwrap(),
            vec![
                bytes::Bytes::from_static(b"document"),
                bytes::Bytes::from_static(b"document")
            ]
        );
        for id in [sent.message_id, reply.message_id] {
            let row = fixture
                .state
                .db
                .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
                .find_one(doc! {"_id": id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.get_str("content_type").unwrap(), "file");
            assert!(row.get_array("attachments").unwrap().is_empty());
            for prohibited in [
                "bytes",
                "caption",
                "filename",
                "private-name",
                "private caption",
                "ZG9jdW1lbnQ=",
            ] {
                assert!(!row.to_string().contains(prohibited));
            }
        }
        assert!(matches!(
            validate_reply_for_adapter(&media_body(), &RecordingSendAdapter::default()),
            Err(AppError::ValidationError(_))
        ));
        let mut many = media_body();
        many.attachments = vec![many.attachments[0].clone(); 11];
        assert!(matches!(
            validate_reply_for_adapter(&many, &adapter),
            Err(AppError::ValidationError(_))
        ));
        assert!(matches!(
            update_reply(
                State(fixture.state.clone()),
                HeaderMap::new(),
                OptionalAuthUser(Some(auth)),
                Json(UpdateReplyRequest {
                    message_id: "platform".into(),
                    outbound_message_id: None,
                    reply: media_body()
                })
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        fixture.state.db.drop().await.unwrap();
    }

    async fn store_media_fixture(fixture: &mut ReplyTokenFixture) {
        fixture.message.attachments = vec![crate::models::channel_message::StoredAttachment {
            content_type: "file".into(),
            provider_ref: "provider-file-id".into(),
            platform_message_id: Some("123".into()),
            file_key: None,
            image_key: None,
            filename: Some("private.pdf".into()),
            mime_type: Some("application/pdf".into()),
            size_bytes: Some(16),
        }];
        fixture
            .state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .replace_one(doc! {"_id": &fixture.message.id}, &fixture.message)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn retained_reply_tokens_check_consent_for_reply_edit_and_attachment() {
        use crate::services::{consent_service, key_service::client_keys};
        let mut f = setup_reply_token_fixture("relay_client_key").await.unwrap();
        store_media_fixture(&mut f).await;
        let state = &f.state;
        let db = &state.db;
        let user = &f.api_key.user_id;
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                user,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let client = client_keys::tests::bind_client(db, user, &f.api_key.id, vec![]).await;
        let reply_claims = valid_reply_claims(&f);
        let usage = reply_token_use(&reply_claims).unwrap();
        let token = encode_reply_claims(state, &reply_claims);
        let reply_headers = bearer_headers(&token);
        let reply = reply_request(&f.message.id);
        let claims = valid_reply_claims(&f);
        let edit_headers = bearer_headers(&encode_reply_claims(state, &claims));
        insert_reply_token_use(&f, &claims).await;
        let edit = update_reply_request(f.outbound_message.platform_message_id.as_deref().unwrap());
        let adapter = RecordingSendAdapter {
            media: true,
            ..Default::default()
        };
        let attachment = async || {
            let context =
                resolve_reply_token_message_context(state, &token, &f.message.id, false).await?;
            fetch_resolved_attachment(state, context, 0, &adapter).await
        };
        resolve_reply_request_context(state, &reply_headers, None, &reply)
            .await
            .unwrap();
        resolve_edit_request_context(state, &edit_headers, None, &edit)
            .await
            .unwrap();
        assert!(attachment().await.is_ok());
        consent_service::revoke_consent(db, user, &client)
            .await
            .unwrap();
        for cleanup in [false, true] {
            if cleanup {
                client_keys::clean_withdrawn(db, &mut String::new())
                    .await
                    .unwrap();
            }
            assert_eq!(
                db.collection::<ApiKey>(API_KEYS)
                    .find_one(doc! {"_id":&f.api_key.id})
                    .await
                    .unwrap()
                    .unwrap()
                    .is_active,
                !cleanup
            );
            assert!(matches!(
                resolve_reply_request_context(state, &reply_headers, None, &reply).await,
                Err(AppError::Unauthorized(_))
            ));
            assert!(matches!(
                resolve_edit_request_context(state, &edit_headers, None, &edit).await,
                Err(AppError::Unauthorized(_))
            ));
            assert!(matches!(attachment().await, Err(AppError::Unauthorized(_))));
            assert!(matches!(
                channel_relay_service::consume_reply_token_use(db, &usage, user).await,
                Err(AppError::Unauthorized(_))
            ));
            assert!(
                !reply_token_has_been_consumed(state, &usage.id)
                    .await
                    .unwrap()
            );
            let part = crate::services::channel_platform::OutboundReply {
                text: Some("reply".into()),
                attachments: vec![],
                reply_to_platform_message_id: None,
                metadata: None,
            };
            let credentials = crate::services::channel_platform::BotCredentials {
                token: "bot-token",
                platform_bot_id: Some(&f.bot.platform_bot_id),
                platform_secrets: None,
                billing: None,
            };
            let sent = Box::pin(crate::services::channel_reply_delivery::send_parts(
                db,
                &state.http_client,
                &adapter,
                &f.bot,
                &f.message,
                &f.api_key.id,
                &f.conversation.platform_conversation_id,
                &credentials,
                vec![part],
            ))
            .await;
            assert!(matches!(sent, Err(AppError::Unauthorized(_))));
        }
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn channel_media_reads_auth_bindings_and_never_consume_reply_token() {
        let Some(mut fixture) = setup_reply_token_fixture("channel_media_reads").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        store_media_fixture(&mut fixture).await;
        let adapter = RecordingSendAdapter {
            media: true,
            ..Default::default()
        };
        let token = valid_reply_token(&fixture);
        let claims =
            jwt::validate_relay_reply_token(&fixture.state.jwt_keys, &fixture.state.config, &token)
                .unwrap();
        for _ in 0..2 {
            let context = resolve_reply_token_message_context(
                &fixture.state,
                &token,
                &fixture.message.id,
                false,
            )
            .await
            .unwrap();
            let response = fetch_resolved_attachment(&fixture.state, context, 0, &adapter)
                .await
                .unwrap();
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            assert_eq!(response.headers()["content-type"], "application/pdf");
            assert_eq!(response.headers()["content-length"], "16");
            assert!(
                !response.headers()["content-disposition"]
                    .to_str()
                    .unwrap()
                    .contains('\r')
            );
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 100)
                    .await
                    .unwrap(),
                b"private document"[..]
            );
        }
        assert!(
            !reply_token_has_been_consumed(&fixture.state, &claims.jti)
                .await
                .unwrap()
        );
        let body = AsyncReplyRequest {
            thread_reply: false,
            message_id: fixture.message.id.clone(),
            reply: media_body(),
        };
        let auth = api_key_auth_user(&fixture.api_key);
        let context = resolve_api_key_reply_context(&fixture.state, &auth, &body)
            .await
            .unwrap();
        assert!(
            fetch_resolved_attachment(&fixture.state, context, 0, &adapter)
                .await
                .is_ok()
        );
        let context = resolve_api_key_reply_context(&fixture.state, &auth, &body)
            .await
            .unwrap();
        let missing = fetch_resolved_attachment(&fixture.state, context, 1, &adapter)
            .await
            .unwrap_err();
        assert!(matches!(missing, AppError::ChannelAttachmentNotFound));
        assert_eq!(
            axum::response::IntoResponse::into_response(missing).status(),
            axum::http::StatusCode::NOT_FOUND
        );
        for method in [
            AuthMethod::Relay,
            AuthMethod::Delegated,
            AuthMethod::ServiceAccount,
        ] {
            let mut wrong = auth.clone();
            wrong.auth_method = method;
            assert!(matches!(
                resolve_api_key_reply_context(&fixture.state, &wrong, &body).await,
                Err(AppError::Forbidden(_))
            ));
        }
        let mut wrong = auth.clone();
        wrong.api_key_id = Some(Uuid::new_v4().to_string());
        assert!(matches!(
            resolve_api_key_reply_context(&fixture.state, &wrong, &body).await,
            Err(AppError::Forbidden(_))
        ));
        let other = fixture.outbound_message.id.clone();
        assert!(
            resolve_reply_token_message_context(&fixture.state, &token, &other, false)
                .await
                .is_err()
        );
        // Still available for the single authorized send after repeated downloads.
        resolve_reply_token_context(&fixture.state, &token, &body)
            .await
            .unwrap();
        assert!(
            !reply_token_has_been_consumed(&fixture.state, &claims.jti)
                .await
                .unwrap()
        );
        fixture
            .state
            .db
            .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &fixture.bot.id},
                doc! {"$set":{"is_active":false}},
            )
            .await
            .unwrap();
        assert!(matches!(
            resolve_reply_token_message_context(&fixture.state, &token, &fixture.message.id, false)
                .await,
            Err(AppError::ChannelBotInactive(_))
        ));
        fixture.conversation.platform = "device".into();
        fixture
            .state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .replace_one(
                doc! {"_id": &fixture.conversation.id},
                &fixture.conversation,
            )
            .await
            .unwrap();
        assert!(matches!(
            resolve_reply_token_message_context(&fixture.state, &token, &fixture.message.id, false)
                .await,
            Err(AppError::DeviceChannelReplyNotAllowed)
        ));
        fixture.state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn channel_media_http_auth_and_route_body_limits() {
        use axum::{
            body::Body,
            extract::DefaultBodyLimit,
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;
        let Some(mut fixture) = setup_reply_token_fixture("channel_media_http").await else {
            eprintln!("no local MongoDB available");
            return;
        };
        store_media_fixture(&mut fixture).await;
        fixture.message.attachments[0].provider_ref = "https://unapproved.example/private".into();
        fixture
            .state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .replace_one(doc! {"_id": &fixture.message.id}, &fixture.message)
            .await
            .unwrap();
        let raw_key = "nyxid_ag_media_http_fixture";
        fixture
            .state
            .db
            .collection::<ApiKey>(API_KEYS)
            .update_one(
                doc! {"_id": &fixture.api_key.id},
                doc! {"$set":{"key_hash": crate::crypto::token::hash_token(raw_key)}},
            )
            .await
            .unwrap();
        fixture
            .state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &fixture.api_key.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        // The production outer 1 MiB cap must be overridden only for reply/send.
        fixture.state.config.channel_media_max_bytes = 1024 * 1024;
        let (_, router) = crate::routes::build_router_with_state(fixture.state.clone());
        let app = router
            .layer(DefaultBodyLimit::max(1024 * 1024))
            .with_state(fixture.state.clone());
        let token = valid_reply_token(&fixture);
        let claims =
            jwt::validate_relay_reply_token(&fixture.state.jwt_keys, &fixture.state.config, &token)
                .unwrap();
        for bearer in [&token, raw_key] {
            for (index, status) in [(0, StatusCode::BAD_GATEWAY), (1, StatusCode::NOT_FOUND)] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(format!(
                                "/api/v1/channel-relay/messages/{}/attachments/{index}",
                                fixture.message.id
                            ))
                            .header("authorization", format!("Bearer {bearer}"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), status);
                let bytes = axum::body::to_bytes(response.into_body(), 8192)
                    .await
                    .unwrap();
                assert!(!String::from_utf8_lossy(&bytes).contains("unapproved.example"));
            }
        }
        assert!(
            !reply_token_has_been_consumed(&fixture.state, &claims.jti)
                .await
                .unwrap()
        );
        let text = "x".repeat(1024 * 1024 + 100);
        for path in ["reply", "send", "reply/update"] {
            let body = if path == "send" {
                serde_json::json!({"conversation_id":fixture.conversation.id,"message":{"text":text}})
            } else {
                serde_json::json!({"message_id":"missing", "reply":{"text":text}})
            };
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/v1/channel-relay/{path}"))
                        .header("authorization", format!("Bearer {raw_key}"))
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            if path == "reply/update" {
                assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
            } else {
                assert_ne!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
            }
        }
        // A body above the configured route cap fails before any platform effect.
        let large = serde_json::json!({"message_id":"missing","reply":{"text":"x".repeat(2 * 1024 * 1024)}});
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/channel-relay/reply")
                    .header("authorization", format!("Bearer {raw_key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(large.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        // Downloads consume the assigned key's configured bucket before provider work.
        fixture
            .state
            .db
            .collection::<ApiKey>(API_KEYS)
            .update_one(
                doc! {"_id": &fixture.api_key.id},
                doc! {"$set": {"rate_limit_per_second": 1, "rate_limit_burst": 1}},
            )
            .await
            .unwrap();
        for expected in [StatusCode::BAD_GATEWAY, StatusCode::TOO_MANY_REQUESTS] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/v1/channel-relay/messages/{}/attachments/0",
                            fixture.message.id
                        ))
                        .header("authorization", format!("Bearer {raw_key}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        fixture.state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn aurinko_reply_auth_retries_preflight_and_rejects_old_route_authority() {
        let mut fixture = setup_reply_token_fixture("aurinko_reply_auth")
            .await
            .expect("real Mongo required");
        for (collection, id) in [
            (crate::models::channel_bot::COLLECTION_NAME, &fixture.bot.id),
            (
                crate::models::channel_conversation::COLLECTION_NAME,
                &fixture.conversation.id,
            ),
            (
                crate::models::channel_message::COLLECTION_NAME,
                &fixture.message.id,
            ),
        ] {
            fixture
                .state
                .db
                .collection::<bson::Document>(collection)
                .update_one(
                    doc! { "_id": id },
                    doc! { "$set": { "platform": "aurinko" } },
                )
                .await
                .unwrap();
        }
        fixture.bot.platform = "aurinko".into();
        fixture.conversation.platform = "aurinko".into();
        fixture.message.platform = "aurinko".into();
        let token = valid_reply_token(&fixture);
        let request = reply_request(&fixture.message.id);
        for _ in 0..2 {
            resolve_reply_token_context(&fixture.state, &token, &request)
                .await
                .unwrap();
            resolve_api_key_reply_context(
                &fixture.state,
                &api_key_auth_user(&fixture.api_key),
                &request,
            )
            .await
            .unwrap();
        }
        assert_eq!(
            fixture
                .state
                .db
                .collection::<ReplyTokenUse>(REPLY_TOKEN_USES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        fixture
            .state
            .db
            .collection::<ChannelConversation>(CONVERSATIONS)
            .update_one(
                doc! { "_id": &fixture.conversation.id },
                doc! { "$set": { "agent_api_key_id": Uuid::new_v4().to_string() } },
            )
            .await
            .unwrap();
        assert!(
            resolve_reply_token_context(&fixture.state, &token, &request)
                .await
                .is_err()
        );
        assert!(
            resolve_api_key_reply_context(
                &fixture.state,
                &api_key_auth_user(&fixture.api_key),
                &request
            )
            .await
            .is_err()
        );
    }
}

#[cfg(test)]
#[path = "channel_x_public_tests.rs"]
mod x_public_tests;

#[cfg(test)]
#[path = "channel_activity_tests.rs"]
mod activity_tests;

#[cfg(test)]
#[path = "channel_meta_integration_tests.rs"]
pub(in crate::handlers) mod meta_integration_tests;

//! Channel relay service: message storage, agent callback delivery, and reply
//! handling.
//!
//! Responsible for persisting inbound/outbound messages, forwarding inbound
//! messages to agent callback URLs with RS256 callback JWTs plus transitional
//! HMAC signatures, and recording callback delivery status.

use crate::crypto::hmac_keys::HmacKeyInit;
use chrono::Utc;
use futures::TryStreamExt;
use hmac::{Hmac, Mac};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::AppConfig;
use crate::errors::{AppError, AppResult};
use crate::models::channel_message::{
    COLLECTION_NAME, CallbackDisposition, CallbackRefusal, ChannelMessage, TextCompleteness,
};
use crate::services::channel_platform::InboundMessage;

type HmacSha256 = Hmac<Sha256>;

// ---------------------------------------------------------------------------
// Callback payload types (sent to agent)
// ---------------------------------------------------------------------------

/// Normalized message payload delivered to the agent's callback URL.
#[derive(Clone, Serialize)]
pub struct CallbackPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_context: Option<crate::models::channel_thread::ChannelThreadFacts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<super::channel_activity_service::CallbackActivity>,
    pub message_id: String,
    pub correlation_id: String,
    pub platform: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_access_token: Option<String>,
    pub agent: CallbackAgent,
    pub conversation: CallbackConversation,
    pub sender: CallbackSender,
    pub content: CallbackContent,
    /// NyxID internal message ID of the message being replied to (if known).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    /// Platform-native message ID of the message being replied to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_platform_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub timestamp: String,
    /// Raw platform-specific webhook payload. Agents that need access to
    /// platform features (Telegram inline keyboards, Discord embeds, Lark
    /// cards, etc.) can read this instead of the normalized fields above.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_platform_data: Option<serde_json::Value>,
}

impl std::fmt::Debug for CallbackPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CallbackPayload([REDACTED])")
    }
}
impl std::fmt::Debug for CallbackContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CallbackContent([REDACTED])")
    }
}
impl std::fmt::Debug for CallbackAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CallbackAttachment([REDACTED])")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CallbackAgent {
    pub api_key_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CallbackConversation {
    pub id: String,
    pub platform_id: String,
    #[serde(rename = "type")]
    pub conversation_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CallbackSender {
    pub platform_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct CallbackContent {
    #[serde(rename = "type")]
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<CallbackAttachment>,
}

#[derive(Clone, Serialize)]
pub struct CallbackAttachment {
    pub download_url: String,
    pub content_type: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

// ---------------------------------------------------------------------------
// Message storage
// ---------------------------------------------------------------------------

/// Check existing metadata before dispatching retries for adapters that opt in.
/// This lookup is best-effort; it does not claim concurrent deliveries atomically.
pub async fn inbound_platform_message_exists(
    db: &mongodb::Database,
    channel_bot_id: &str,
    platform: &str,
    platform_message_id: &str,
) -> AppResult<bool> {
    Ok(db
        .collection::<mongodb::bson::Document>(COLLECTION_NAME)
        .find_one(doc! {
            "channel_bot_id": channel_bot_id,
            "platform": platform,
            "platform_message_id": platform_message_id,
            "direction": "inbound",
        })
        .projection(doc! { "_id": 1 })
        .await?
        .is_some())
}

/// Persist inbound-message metadata (platform -> agent direction).
///
/// Per ADR-013, this record stores routing metadata only — not the message
/// body, attachment bytes, or raw webhook payload. Provider handles and
/// descriptive inbound attachment metadata are retained for authorized downloads. The full message content is
/// held in memory for the duration of the callback forward and then
/// discarded. Downstream agents keep any history they need.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub async fn store_inbound_message_with_id(
    db: &mongodb::Database,
    channel_bot_id: &str,
    conversation_id: &str,
    user_id: &str,
    platform: &str,
    inbound: &InboundMessage,
    agent_api_key_id: &str,
    message_id: &str,
) -> AppResult<ChannelMessage> {
    let message = inbound_metadata(
        channel_bot_id,
        conversation_id,
        user_id,
        platform,
        inbound,
        agent_api_key_id,
        message_id,
    );

    db.collection::<ChannelMessage>(COLLECTION_NAME)
        .insert_one(&message)
        .await?;

    Ok(message)
}

/// Extract the provider's authenticated update identity. The raw payload is
/// only passed here after the platform adapter has verified and parsed the
/// inbound webhook, so this value is persisted as an ingress fact rather than
/// accepted from a callback retry. Telegram's update_id is deliberately kept
/// separate from message_id: edits retain message_id but receive a new update.
pub(crate) fn native_event_id(platform: &str, raw: &serde_json::Value) -> Option<String> {
    let value = match platform {
        "telegram" | "telegram-new" => raw
            .get("update_id")
            .and_then(serde_json::Value::as_i64)
            .filter(|id| *id >= 0)
            .map(|id| id.to_string()),
        "lark" | "feishu" => raw
            .pointer("/header/event_id")
            .or_else(|| raw.get("event_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        _ => None,
    }?;
    (!value.is_empty() && value.len() <= 256).then_some(value)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn inbound_metadata(
    channel_bot_id: &str,
    conversation_id: &str,
    user_id: &str,
    platform: &str,
    inbound: &InboundMessage,
    agent_api_key_id: &str,
    message_id: &str,
) -> ChannelMessage {
    let is_telegram = super::channel_platform::canonical_platform(platform) == "telegram";
    let telegram_attachments =
        is_telegram.then(|| super::telegram_input::relay_attachments(inbound));
    let attachments = telegram_attachments
        .as_deref()
        .unwrap_or(&inbound.attachments);
    let is_lark_file = matches!(platform, "lark" | "feishu")
        && matches!(inbound.content_type.as_str(), "file" | "audio" | "video");
    let effective_file_name = is_lark_file
        .then(|| super::channel_adapters::lark::effective_file_name(&inbound.raw_data))
        .flatten();
    ChannelMessage {
        text_completeness: inbound.text.as_ref().map(|text| TextCompleteness {
            original_bytes: text.len(),
            truncated: false,
        }),
        effective_attachment_filenames: if is_lark_file {
            attachments
                .iter()
                .map(|a| {
                    effective_file_name.clone().or_else(|| {
                        super::attachment_filename::original_name(
                            a.filename.as_deref(),
                            super::assistant_upload_service::MAX_FILENAME_CHARS,
                        )
                    })
                })
                .collect()
        } else {
            Vec::new()
        },
        guest_transport_audience: None,
        guest_transport_shared_room_verified: false,
        guest_relay: None,
        hosted_guest_selector_unavailable: false,
        embedded_attachments: inbound.embedded_attachments.clone(),
        embedded_attachments_omitted: inbound.embedded_attachments_omitted,
        duplicate_of_media_key: None,
        original_message: is_telegram.then(|| super::telegram_input::original(&inbound.raw_data)),
        meta_authority: None,
        nyxbot_admission: None,
        thread_context: None,
        activity: None,
        platform_send: None,
        attachments: attachments
            .iter()
            .map(|a| crate::models::channel_message::StoredAttachment {
                content_type: a.content_type.clone(),
                provider_ref: a.url.clone(),
                platform_message_id: a.platform_message_id.clone(),
                file_key: a.file_key.clone(),
                image_key: a.image_key.clone(),
                filename: a.filename.clone(),
                mime_type: a.mime_type.clone(),
                size_bytes: a.size_bytes,
            })
            .collect(),
        id: message_id.to_string(),
        channel_bot_id: Some(channel_bot_id.to_string()),
        conversation_id: conversation_id.to_string(),
        platform_conversation_id: Some(inbound.conversation_id.clone()),
        user_id: user_id.to_string(),
        direction: "inbound".to_string(),
        platform: platform.to_string(),
        platform_message_id: Some(inbound.platform_message_id.clone()),
        native_event_id: native_event_id(platform, &inbound.raw_data),
        sender_platform_id: Some(inbound.sender_platform_id.clone()),
        sender_display_name: inbound.sender_display_name.clone(),
        content_type: inbound.content_type.clone(),
        thread_id: inbound.thread_id.clone(),
        agent_api_key_id: Some(agent_api_key_id.to_string()),
        callback_status: Some("pending".to_string()),
        callback_failure_reason: None,
        callback_http_status: None,
        telegram_media_callback: None,
        callback_disposition: None,
        reply_to_message_id: None,
        platform_reply_message_id: None,
        reply_to_platform_message_id: inbound.reply_to_platform_message_id.clone(),
        created_at: Utc::now(),
        updated_at: None,
    }
}

/// Write the bot in the same transaction as creating a journal or observation.
/// A completed provider send can still be recorded after a normal disconnect.
/// Erasure writes this row before removing any of its identifying records.
pub(crate) async fn fence_meta_observation(
    db: &mongodb::Database,
    tx: &mut mongodb::ClientSession,
    bot_id: &str,
    platform: &str,
    require_active: bool,
) -> AppResult<()> {
    if db
        .collection::<bson::Document>("channel_meta_erasure_fences")
        .find_one(doc! {"_id": bot_id})
        .session(&mut *tx)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict("Meta inbox data is being erased".into()));
    }
    let mut filter = doc! {"_id": bot_id, "platform": platform};
    if require_active {
        filter.insert("is_active", true);
    }
    if db
        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
        .update_one(filter, doc! {"$inc":{"meta_observation_revision":1_i64}})
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(AppError::Conflict("Meta inbox is unavailable".into()));
    }
    Ok(())
}

/// Persist outbound-message metadata (agent -> platform direction).
///
/// Per ADR-013, the reply *text* is not stored here. The caller passes the
/// text straight through to the platform adapter and only routing metadata
/// survives in MongoDB.
#[allow(clippy::too_many_arguments)]
pub async fn store_outbound_message(
    db: &mongodb::Database,
    channel_bot_id: &str,
    conversation_id: &str,
    user_id: &str,
    platform: &str,
    agent_api_key_id: &str,
    reply_to_message_id: Option<&str>,
    platform_message_id: Option<&str>,
    platform_conversation_id: Option<&str>,
    content_type: &str,
    platform_send: Option<crate::models::channel_delivery::PlatformSendRecord>,
) -> AppResult<ChannelMessage> {
    store_outbound_with_guest_turn(
        db,
        channel_bot_id,
        conversation_id,
        user_id,
        platform,
        agent_api_key_id,
        reply_to_message_id,
        platform_message_id,
        platform_conversation_id,
        content_type,
        platform_send,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn store_outbound_with_guest_turn(
    db: &mongodb::Database,
    channel_bot_id: &str,
    conversation_id: &str,
    user_id: &str,
    platform: &str,
    agent_api_key_id: &str,
    reply_to_message_id: Option<&str>,
    platform_message_id: Option<&str>,
    platform_conversation_id: Option<&str>,
    content_type: &str,
    platform_send: Option<crate::models::channel_delivery::PlatformSendRecord>,
    guest_turn: Option<&super::channel_guest_access::GuestTurn>,
) -> AppResult<ChannelMessage> {
    let now = Utc::now();
    let message = ChannelMessage {
        text_completeness: None,
        effective_attachment_filenames: Vec::new(),
        guest_transport_audience: None,
        guest_transport_shared_room_verified: false,
        guest_relay: guest_turn.cloned(),
        hosted_guest_selector_unavailable: false,
        embedded_attachments: Vec::new(),
        embedded_attachments_omitted: 0,
        duplicate_of_media_key: None,
        original_message: None,
        meta_authority: None,
        nyxbot_admission: None,
        thread_context: None,
        activity: None,
        platform_send,
        attachments: vec![],
        id: uuid::Uuid::new_v4().to_string(),
        channel_bot_id: Some(channel_bot_id.to_string()),
        conversation_id: conversation_id.to_string(),
        platform_conversation_id: platform_conversation_id.map(String::from),
        user_id: user_id.to_string(),
        direction: "outbound".to_string(),
        platform: platform.to_string(),
        platform_message_id: platform_message_id.map(String::from),
        native_event_id: None,
        sender_platform_id: None,
        sender_display_name: None,
        content_type: content_type.to_string(),
        thread_id: None,
        agent_api_key_id: Some(agent_api_key_id.to_string()),
        callback_status: None,
        callback_failure_reason: None,
        callback_http_status: None,
        telegram_media_callback: None,
        callback_disposition: None,
        reply_to_message_id: reply_to_message_id.map(String::from),
        platform_reply_message_id: None,
        reply_to_platform_message_id: None,
        created_at: now,
        updated_at: Some(now),
    };

    if crate::services::channel_adapters::meta::is_meta(platform) {
        let args = (
            db.clone(),
            message.clone(),
            channel_bot_id.to_owned(),
            platform.to_owned(),
        );
        crate::services::transaction_service::run_db_only(
            db,
            &args,
            |tx, (db, message, channel_bot_id, platform)| {
                Box::pin(async move {
                    super::erasure_admission::fence_in_session(db,&message.user_id,tx).await?;
                    let mut document=bson::to_document(message).map_err(|_|AppError::Internal("Message metadata unavailable".into()))?;
                    if let Some(source)=message.reply_to_message_id.as_deref() {
                        let source_row=db.collection::<bson::Document>(COLLECTION_NAME).find_one(doc! {
                            "_id":source,"channel_bot_id":channel_bot_id,"user_id":&message.user_id,"direction":"inbound","platform":platform,
                        }).session(&mut *tx).await?.ok_or_else(super::channel_meta_service::grants::incomplete)?;
                        let grant=super::channel_meta_service::scopes::source_document_in_session(db,tx,&source_row).await?
                            .ok_or_else(super::channel_meta_service::grants::incomplete)?;
                        if grant.bot_id!=*channel_bot_id || source_row.get_str("user_id")!=Ok(message.user_id.as_str()) {
                            return Err(super::channel_meta_service::grants::incomplete());
                        }
                        super::channel_meta_service::scopes::fence_reference(db,tx,&grant,false).await?;
                        document.insert("meta_grant",bson::to_bson(&grant).map_err(|_|super::channel_meta_service::grants::incomplete())?);
                    } else {
                        // Ordinary unbound controls retain their existing bot-wide fence.
                        fence_meta_observation(db, tx, channel_bot_id, platform, false).await?;
                    }
                    db.collection::<bson::Document>(COLLECTION_NAME)
                        .insert_one(document)
                        .session(&mut *tx)
                        .await?;
                    Ok(())
                })
            },
        )
        .await?;
    } else {
        db.collection::<ChannelMessage>(COLLECTION_NAME)
            .insert_one(&message)
            .await?;
    }

    // The send and its history row have succeeded. A summary write failure must
    // not trigger another send; management reads also consult retained history.
    if db
        .collection::<bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
        .update_one(
            doc! { "_id": conversation_id, "user_id": user_id, "channel_bot_id": channel_bot_id },
            doc! { "$max": { "last_message_at": bson::DateTime::from_chrono(message.created_at) } },
        )
        .await
        .is_err()
    {
        tracing::warn!(%conversation_id, "Could not update route last message time");
    }

    Ok(message)
}

/// Persist a metadata-only `ChannelMessage` record for an HTTP Event Gateway
/// event (NyxID#221). The record is what the downstream agent's reply looks
/// up through `POST /api/v1/channel-relay/reply` — without it, async replies
/// to device events would 404.
///
/// Per ADR-013 the row stores only routing metadata: no payload, no source
/// envelope body. The caller passes the original client-supplied event id
/// separately as `platform_message_id` so operators can correlate events by
/// their upstream ID without needing the envelope content.
///
/// `inherited_thread_id` carries forward a routing-metadata thread id from
/// the conversation's most recent webhook-driven inbound message. This
/// covers:
///
/// - Discord deferred-interaction follow-up tokens
///   (`interaction:{app}:{token}`) so `async_reply()` can still route
///   replies through Discord's interaction webhook.
/// - Telegram forum-topic ids so replies stay scoped to the originating
///   topic instead of landing in the root chat.
///
/// Pass `None` when there is no thread context to carry forward.
#[allow(clippy::too_many_arguments)]
pub async fn store_device_event_message(
    db: &mongodb::Database,
    channel_bot_id: Option<&str>,
    conversation_id: &str,
    platform_conversation_id: &str,
    user_id: &str,
    client_event_id: &str,
    source: &str,
    event_type: &str,
    agent_api_key_id: &str,
    inherited_thread_id: Option<String>,
) -> AppResult<ChannelMessage> {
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
        id: uuid::Uuid::new_v4().to_string(),
        channel_bot_id: channel_bot_id.map(String::from),
        conversation_id: conversation_id.to_string(),
        platform_conversation_id: Some(platform_conversation_id.to_string()),
        user_id: user_id.to_string(),
        direction: "inbound".to_string(),
        platform: "device".to_string(),
        // The client-supplied envelope event_id survives here purely as a
        // correlation handle — it is NOT used as the NyxID message_id.
        platform_message_id: Some(client_event_id.to_string()),
        native_event_id: None,
        sender_platform_id: Some(source.to_string()),
        sender_display_name: None,
        content_type: event_type.to_string(),
        thread_id: inherited_thread_id,
        agent_api_key_id: Some(agent_api_key_id.to_string()),
        callback_status: Some("pending".to_string()),
        callback_failure_reason: None,
        callback_http_status: None,
        telegram_media_callback: None,
        callback_disposition: None,
        reply_to_message_id: None,
        platform_reply_message_id: None,
        reply_to_platform_message_id: None,
        created_at: Utc::now(),
        updated_at: None,
    };

    db.collection::<ChannelMessage>(COLLECTION_NAME)
        .insert_one(&message)
        .await?;

    Ok(message)
}

// ---------------------------------------------------------------------------
// Callback delivery
// ---------------------------------------------------------------------------

/// Outcome of a single callback delivery attempt.
///
/// `http_status` carries the actual HTTP status returned by the agent when a
/// response was received, or `None` when the request never reached the agent
/// (transport error). Callers record this into audit logs so operators can
/// distinguish between a tolerated legacy 200 reply, a clean 202, and a
/// downstream 500/404.
#[derive(Debug)]
pub struct CallbackDelivery {
    pub http_status: Option<u16>,
    pub disposition: Option<CallbackDisposition>,
    pub result: AppResult<()>,
}

/// Whether `route_api_key_id` routes an organization's bot to the NyxBot of
/// the admin who linked it. Such a callback carries no `X-NyxID-User-Token`:
/// that token names the bot's owner (the organization), while the Agent Event
/// Gateway binds it to the channel's owner (the linking admin) and refuses the
/// whole delivery on a mismatch (HTTP 401 `relay_user_mismatch`). No NyxBot
/// receiver reads the token, and personal bots keep it unchanged.
pub(crate) async fn is_linked_org_nyxbot_route(
    db: &mongodb::Database,
    bot_id: &str,
    route_api_key_id: &str,
) -> AppResult<bool> {
    use crate::models::nyxbot_channel::COLLECTION_NAME as CHANNELS;
    Ok(db
        .collection::<mongodb::bson::Document>(CHANNELS)
        .find_one(doc! {
            "channel_bot_id": bot_id,
            "bot_owner_id": {"$type": "string"},
            // A transport move builds the next route beside the current one.
            "$or": [
                {"route_api_key_id": route_api_key_id},
                {"pending_route_api_key_id": route_api_key_id},
            ],
        })
        .projection(doc! {"_id": 1})
        .await?
        .is_some())
}

pub(super) async fn callback_request(
    db: &mongodb::Database,
    config: &AppConfig,
    bot_id: Option<&str>,
    key_id: &str,
    raw: &str,
) -> AppResult<reqwest::RequestBuilder> {
    callback_request_for_source(db, config, bot_id, key_id, raw, None).await
}

pub(super) async fn callback_request_for_source(
    db: &mongodb::Database,
    config: &AppConfig,
    bot_id: Option<&str>,
    key_id: &str,
    raw: &str,
    required_hosted_route: Option<&str>,
) -> AppResult<reqwest::RequestBuilder> {
    use super::{nyxbot_gateway_service, proxy_destination::http};
    use crate::models::nyxbot_channel::COLLECTION_NAME as CHANNELS;

    // Managed callbacks are constructed from the owning channel and the current
    // server configuration. A matching host alone does not identify a route.
    let direct_prefix = format!(
        "{}/api/v1/nyxbot/relay/",
        config.base_url.trim_end_matches('/')
    );
    let direct = raw
        .strip_prefix(&direct_prefix)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok());
    let gateway = raw
        .rsplit_once("/callbacks/")
        .map(|(_, id)| id)
        .filter(|id| !id.is_empty() && !id.contains(['/', '?', '#']));
    if let Some(bot) = bot_id
        && (direct.is_some() || gateway.is_some())
    {
        let mut filter = doc! {"channel_bot_id":bot, "route_api_key_id":key_id, "status":"active"};
        if let Some(route) = required_hosted_route {
            filter.insert("route_id", route);
        }
        if let Some(id) = direct {
            filter.insert("_id", id);
            if required_hosted_route.is_some() {
                filter.insert("transport", "direct");
            }
        } else if let Some(id) = gateway {
            filter.insert("transport", "gateway");
            filter.insert("gateway_channel_id", id);
        }
        if db
            .collection::<mongodb::bson::Document>(CHANNELS)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?
            .is_some()
        {
            if direct.is_some() {
                return Ok(nyxbot_gateway_service::GATEWAY_HTTP_CLIENT.post(raw));
            }
            if let Some(id) = gateway {
                let service =
                    super::assistant_service::resolve_admin_service_by_slug(db, "cmaeg").await?;
                let base = nyxbot_gateway_service::validated_base(&service.base_url)?;
                let target = format!("{base}/callbacks/{id}");
                if target == raw {
                    return Ok(nyxbot_gateway_service::GATEWAY_HTTP_CLIENT.post(target));
                }
            }
        }
    }
    if required_hosted_route.is_some() {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    let (url, client) = http::public_delivery(raw).map_err(|err| match err {
        AppError::ValidationError(_) => AppError::ChannelRelayFailed(
            super::webhook_delivery_service::DESTINATION_REFUSED.into(),
        ),
        err => err,
    })?;
    Ok(client.post(url))
}

pub(super) fn destination_refused(error: &AppError) -> bool {
    matches!(error, AppError::ChannelRelayFailed(reason) if reason == super::webhook_delivery_service::DESTINATION_REFUSED)
}

/// Forward an inbound message to the agent's callback URL.
///
/// Emits an RS256 callback JWT in `X-NyxID-Callback-Token` whose
/// `body_sha256` claim covers the exact wire body bytes. It also keeps the
/// legacy `X-NyxID-Signature` HMAC header during the dual-emit transition.
/// **Only HTTP 202 is a success.** HTTP 200 is tolerated for legacy clients
/// but the response body is ignored (sync reply mode was deprecated per
/// ADR-013 and NyxID#221 comment 2 — agent replies must flow through
/// `POST /api/v1/channel-relay/reply`).
///
/// Returns a [`CallbackDelivery`] so callers can observe the actual upstream
/// status code in addition to the success/error result.
#[allow(clippy::too_many_arguments)]
pub(super) async fn forward_to_agent(
    request: AppResult<reqwest::RequestBuilder>,
    config: &AppConfig,
    keys: &crate::crypto::jwt::JwtKeys,
    mut payload: CallbackPayload,
    api_key_id: &str,
    api_key_hash: &str,
    user_access_token: Option<&str>,
) -> CallbackDelivery {
    let request = match request {
        Ok(request) => request,
        Err(err) => {
            return CallbackDelivery {
                http_status: None,
                disposition: None,
                result: Err(err),
            };
        }
    };
    let jti = uuid::Uuid::new_v4().to_string();
    payload.correlation_id = jti.clone();

    let body_bytes = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(e) => {
            return CallbackDelivery {
                http_status: None,
                disposition: None,
                result: Err(AppError::Internal(format!(
                    "failed to serialize callback payload: {e}"
                ))),
            };
        }
    };

    let body_sha256 = hex::encode(Sha256::digest(&body_bytes));
    let callback_token = match crate::crypto::jwt::generate_relay_callback_token(
        keys,
        config,
        &jti,
        api_key_id,
        &payload.message_id,
        &payload.platform,
        &body_sha256,
    ) {
        Ok(token) => token,
        Err(e) => {
            return CallbackDelivery {
                http_status: None,
                disposition: None,
                result: Err(e),
            };
        }
    };

    let signature = match compute_hmac_signature(api_key_hash.as_bytes(), &body_bytes) {
        Ok(s) => s,
        Err(e) => {
            return CallbackDelivery {
                http_status: None,
                disposition: None,
                result: Err(e),
            };
        }
    };
    let timestamp = Utc::now().to_rfc3339();

    let timeout =
        std::time::Duration::from_secs(u64::from(config.channel_relay_callback_timeout_secs));

    let mut request = request
        .header("Content-Type", "application/json")
        .header("X-NyxID-Callback-Token", &callback_token)
        .header("X-NyxID-Signature", &signature)
        .header("X-NyxID-Message-Id", &payload.message_id)
        .header("X-NyxID-Timestamp", &timestamp)
        .header("X-NyxID-Platform", &payload.platform)
        .timeout(timeout);

    // Strict callback decoders depend on the signed JSON schema. The relay
    // forwards the full text; receivers can verify its UTF-8 size from the body.
    if let Some(text) = &payload.content.text {
        request = request
            .header("X-NyxID-Text-Original-Bytes", text.len().to_string())
            .header("X-NyxID-Text-Truncated", "false");
    }

    // Include the bot owner's access token so the receiving agent can make
    // NyxID API calls (proxy, approvals, etc.) on behalf of the user.
    if let Some(token) = user_access_token {
        request = request.header("X-NyxID-User-Token", token);
    }

    let response = match request.body(body_bytes).send().await {
        Ok(r) => r,
        Err(e) => {
            return CallbackDelivery {
                http_status: None,
                disposition: None,
                result: Err(AppError::ChannelRelayFailed(
                    if super::proxy_destination::http::denied_address(&e) {
                        super::webhook_delivery_service::DESTINATION_REFUSED.into()
                    } else {
                        "callback request failed".into()
                    },
                )),
            };
        }
    };

    let status = response.status();
    let code = status.as_u16();

    match code {
        202 => CallbackDelivery {
            http_status: Some(202),
            disposition: Some(read_callback_disposition(response).await),
            result: Ok(()),
        },
        200 => {
            tracing::warn!(
                message_id = %payload.message_id,
                "Agent returned 200 with body; sync replies are no longer supported. \
                 Body discarded. Use POST /api/v1/channel-relay/reply for async replies."
            );
            CallbackDelivery {
                http_status: Some(200),
                disposition: None,
                result: Ok(()),
            }
        }
        300..=399 => CallbackDelivery {
            http_status: Some(code),
            disposition: None,
            result: Err(AppError::ChannelRelayFailed(
                super::webhook_delivery_service::DESTINATION_REFUSED.into(),
            )),
        },
        _ => CallbackDelivery {
            http_status: Some(code),
            disposition: None,
            result: Err(AppError::ChannelRelayFailed(format!(
                "callback returned HTTP {status}"
            ))),
        },
    }
}

const CALLBACK_DISPOSITION_MAX_BYTES: usize = 2048;

fn parse_callback_disposition(body: &[u8]) -> CallbackDisposition {
    // CMA's accepted form includes IDs. Recognize that envelope, then discard
    // the IDs; only the disposition and closed refusal code may be persisted.
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
    enum Response {
        Accepted {
            #[serde(default, rename = "event_id")]
            _event_id: Option<String>,
            #[serde(default, rename = "conversation_id")]
            _conversation_id: Option<String>,
        },
        Refused {
            reason: CallbackRefusal,
        },
    }
    if body.len() > CALLBACK_DISPOSITION_MAX_BYTES {
        return CallbackDisposition::Unknown;
    }
    match serde_json::from_slice::<Response>(body) {
        Ok(Response::Accepted { .. }) => CallbackDisposition::Accepted,
        Ok(Response::Refused { reason }) => CallbackDisposition::Refused { reason },
        Err(_) => CallbackDisposition::Unknown,
    }
}

async fn read_callback_disposition(mut response: reqwest::Response) -> CallbackDisposition {
    if response
        .content_length()
        .is_some_and(|n| n > CALLBACK_DISPOSITION_MAX_BYTES as u64)
    {
        return CallbackDisposition::Unknown;
    }
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= CALLBACK_DISPOSITION_MAX_BYTES - body.len() => {
                body.extend_from_slice(&chunk);
            }
            Ok(Some(_)) | Err(_) => return CallbackDisposition::Unknown,
            Ok(None) => return parse_callback_disposition(&body),
        }
    }
}

/// Store only bounded admission codes alongside the existing callback outcome.
pub async fn record_callback_disposition(
    db: &mongodb::Database,
    message_id: &str,
    disposition: &CallbackDisposition,
) -> AppResult<()> {
    db.collection::<ChannelMessage>(COLLECTION_NAME)
        .update_one(
            doc! {"_id": message_id},
            doc! {"$set": {
                "callback_disposition": mongodb::bson::to_bson(disposition)
                    .map_err(|_| AppError::Internal("Invalid callback disposition".into()))?
            }},
        )
        .await?;
    Ok(())
}

/// Update the callback delivery status on a stored message.
pub async fn update_callback_status(
    db: &mongodb::Database,
    message_id: &str,
    status: &str,
) -> AppResult<()> {
    db.collection::<ChannelMessage>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": message_id },
            doc! { "$set": { "callback_status": status }},
        )
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Message queries
// ---------------------------------------------------------------------------

/// Get a single message by ID.
pub async fn get_message(db: &mongodb::Database, message_id: &str) -> AppResult<ChannelMessage> {
    db.collection::<ChannelMessage>(COLLECTION_NAME)
        .find_one(doc! { "_id": message_id })
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Message not found: {message_id}")))
}

#[derive(Deserialize)]
pub(crate) struct StoredRelaySender {
    pub sender_platform_id: String,
    pub sender_display_name: Option<String>,
    #[serde(default)]
    pub hosted_guest_selector_unavailable: bool,
}

/// Resolve the sender recorded at ingress for this direct channel and signed callback.
pub(crate) async fn direct_callback_sender(
    db: &mongodb::Database,
    channel: &crate::models::nyxbot_channel::NyxbotChannel,
    claims: &crate::crypto::jwt::RelayCallbackClaims,
    payload: &serde_json::Value,
) -> AppResult<Option<StoredRelaySender>> {
    let (Some(route), Some(chat), Some(sender)) = (
        channel.route_id.as_deref(),
        payload["conversation"]["platform_id"].as_str(),
        payload["sender"]["platform_id"].as_str(),
    ) else {
        return Ok(None);
    };
    if payload["conversation"]["id"] != route
        || super::channel_platform::canonical_platform(&claims.platform)
            != super::channel_platform::canonical_platform(&channel.platform)
    {
        return Ok(None);
    }
    let collection = if payload["activity"]["reply_supported"] == false {
        crate::models::channel_activity::NOTIFICATIONS_COLLECTION
    } else {
        COLLECTION_NAME
    };
    let filter = doc! {
        "_id": &claims.message_id, "direction": "inbound", "platform": &claims.platform,
        "channel_bot_id": &channel.channel_bot_id,
        "user_id": channel.bot_owner_id.as_deref().unwrap_or(&channel.user_id),
        "agent_api_key_id": &channel.route_api_key_id, "conversation_id": route,
        "platform_conversation_id": chat, "sender_platform_id": sender,
        "thread_id": payload["thread_id"].as_str(),
    };
    Ok(db
        .collection::<StoredRelaySender>(collection)
        .find_one(filter)
        .projection(
            doc! {"_id": 0, "sender_platform_id": 1, "sender_display_name": 1,
            "hosted_guest_selector_unavailable": 1},
        )
        .await?)
}

/// Resolve the outbound row an agent API key may edit: rows the key sent.
///
/// Platform message IDs are not globally unique (Telegram numbers messages
/// per chat), so `outbound_message_id` pins the exact row and an unpinned ID
/// shared by several of the key's rows is a conflict, never a guess.
pub async fn get_outbound_message_for_api_key(
    db: &mongodb::Database,
    api_key_id: &str,
    platform_message_id: &str,
    outbound_message_id: Option<&str>,
) -> AppResult<ChannelMessage> {
    find_unique_outbound_message(
        db,
        doc! { "agent_api_key_id": api_key_id },
        platform_message_id,
        outbound_message_id,
    )
    .await
}

/// Resolve the outbound row a reply token may edit: the reply its key sent
/// to its bound inbound message in its bound conversation.
pub async fn get_outbound_reply_for_inbound(
    db: &mongodb::Database,
    api_key_id: &str,
    conversation_id: &str,
    inbound_message_id: &str,
    platform_message_id: &str,
    outbound_message_id: Option<&str>,
) -> AppResult<ChannelMessage> {
    find_unique_outbound_message(
        db,
        doc! {
            "agent_api_key_id": api_key_id,
            "conversation_id": conversation_id,
            "reply_to_message_id": inbound_message_id,
        },
        platform_message_id,
        outbound_message_id,
    )
    .await
}

async fn find_unique_outbound_message(
    db: &mongodb::Database,
    mut filter: mongodb::bson::Document,
    platform_message_id: &str,
    outbound_message_id: Option<&str>,
) -> AppResult<ChannelMessage> {
    filter.insert("direction", "outbound");
    filter.insert("platform_message_id", platform_message_id);
    if let Some(outbound_message_id) = outbound_message_id {
        filter.insert("_id", outbound_message_id);
    }
    let matches: Vec<ChannelMessage> = db
        .collection::<ChannelMessage>(COLLECTION_NAME)
        .find(filter)
        .limit(2)
        .await?
        .try_collect()
        .await?;

    match matches.as_slice() {
        [message] => Ok(message.clone()),
        [] => Err(AppError::NotFound(format!(
            "Outbound message not found: {platform_message_id}"
        ))),
        _ => Err(AppError::Conflict(format!(
            "Multiple outbound messages found for platform message ID: {platform_message_id}; \
             pass outbound_message_id (the message_id returned by /reply or /send)"
        ))),
    }
}

/// Update the outbound row's `updated_at` timestamp after a successful edit.
pub async fn update_outbound_message_timestamp(
    db: &mongodb::Database,
    message_id: &str,
    updated_at: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let result = db
        .collection::<ChannelMessage>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": message_id, "direction": "outbound" },
            doc! { "$set": { "updated_at": mongodb::bson::DateTime::from_chrono(updated_at) } },
        )
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound(format!(
            "Outbound message not found: {message_id}"
        )));
    }

    Ok(())
}

/// List messages for a conversation with pagination (newest first).
///
/// Returns `(messages, total_count)`.
pub async fn list_messages(
    db: &mongodb::Database,
    conversation_id: &str,
    owner_id: &str,
    page: u64,
    per_page: u64,
) -> AppResult<(Vec<ChannelMessage>, u64)> {
    let filter = doc! { "conversation_id": conversation_id, "user_id": owner_id };

    let total = db
        .collection::<ChannelMessage>(COLLECTION_NAME)
        .count_documents(filter.clone())
        .await?;

    let per_page = per_page.clamp(1, 100);
    let skip = (page.saturating_sub(1)).saturating_mul(per_page);
    let messages: Vec<ChannelMessage> = db
        .collection::<ChannelMessage>(COLLECTION_NAME)
        .find(filter)
        .sort(doc! { "created_at": -1 })
        .skip(skip)
        .limit(per_page as i64)
        .await?
        .try_collect()
        .await?;

    Ok((messages, total))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Compute HMAC-SHA256 signature of the given body using the provided key.
fn compute_hmac_signature(key: &[u8], body: &[u8]) -> AppResult<String> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|e| AppError::Internal(format!("HMAC key error: {e}")))?;
    mac.update(body);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

// ---------------------------------------------------------------------------
// Payload builders
// ---------------------------------------------------------------------------

/// Build a [`CallbackPayload`] from the stored message and routing context.
pub fn build_callback_payload(
    message: &ChannelMessage,
    conversation: &crate::models::channel_conversation::ChannelConversation,
    api_key_id: &str,
    api_key_name: &str,
    inbound: &InboundMessage,
    reply_token: Option<String>,
    base_url: &str,
) -> CallbackPayload {
    let guest = message.guest_relay.as_ref();
    let attachments: Vec<CallbackAttachment> = inbound
        .attachments
        .iter()
        .filter(|_| guest.is_none())
        .enumerate()
        .map(|(index, a)| CallbackAttachment {
            download_url: super::channel_media_service::download_url(base_url, &message.id, index),
            content_type: a.content_type.clone(),
            url: a.url.clone(),
            platform_message_id: a.platform_message_id.clone(),
            file_key: a.file_key.clone(),
            image_key: a.image_key.clone(),
            filename: a.filename.clone(),
            mime_type: a.mime_type.clone(),
            size_bytes: a.size_bytes,
        })
        .collect();

    CallbackPayload {
        guest_access_token: None,
        thread_context: guest
            .is_none()
            .then(|| message.thread_context.clone())
            .flatten(),
        activity: None,
        message_id: message.id.clone(),
        correlation_id: String::new(),
        platform: message.platform.clone(),
        reply_token,
        agent: CallbackAgent {
            api_key_id: api_key_id.to_string(),
            name: api_key_name.to_string(),
        },
        conversation: CallbackConversation {
            id: conversation.id.clone(),
            // Use the actual inbound chat context: a default route may have
            // a wildcard ID and a configured type different from this chat.
            platform_id: inbound.conversation_id.clone(),
            // Likewise the message's own chat type (`private`, `group`,
            // `channel`): a default route answers every kind of chat, and its
            // configured type says nothing about this one.
            conversation_type: if let Some(guest) = guest {
                match guest.audience {
                    super::channel_guest_access::AnswerAudience::Private => "private",
                    super::channel_guest_access::AnswerAudience::Shared => "group",
                }
                .into()
            } else if inbound.conversation_type.is_empty() {
                conversation.platform_conversation_type.clone()
            } else {
                inbound.conversation_type.clone()
            },
        },
        sender: CallbackSender {
            platform_id: inbound.sender_platform_id.clone(),
            display_name: inbound.sender_display_name.clone(),
        },
        content: CallbackContent {
            content_type: if guest.is_some() {
                "text".into()
            } else {
                inbound.content_type.clone()
            },
            text: inbound.text.clone(),
            attachments,
        },
        reply_to_message_id: None, // NyxID ID not available without a DB lookup
        reply_to_platform_message_id: guest
            .is_none()
            .then(|| inbound.reply_to_platform_message_id.clone())
            .flatten(),
        thread_id: guest.is_none().then(|| inbound.thread_id.clone()).flatten(),
        timestamp: message.created_at.to_rfc3339(),
        raw_platform_data: guest.is_none().then(|| inbound.raw_data.clone()),
    }
}

/// One-use relay dispatch barrier. A failed or uncertain platform effect never
/// removes this row; the token cannot authorize a second send.
pub(crate) async fn consume_reply_token_use(
    db: &mongodb::Database,
    usage: &crate::models::reply_token_use::ReplyTokenUse,
    owner_id: &str,
) -> AppResult<()> {
    let result = super::transaction_service::run_db_only(
        db,
        &(db, usage, owner_id),
        |tx, (db, usage, owner_id)| {
            Box::pin(async move {
                fence_reply_token_owners(db, usage, owner_id, tx).await?;
                db.collection::<crate::models::reply_token_use::ReplyTokenUse>(
                    crate::models::reply_token_use::COLLECTION_NAME,
                )
                .insert_one(*usage)
                .session(tx)
                .await?;
                Ok(())
            })
        },
    )
    .await;
    match result {
        Err(AppError::DatabaseError(error))
            if matches!(error.kind.as_ref(),
            mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write))
                if write.code == 11000) =>
        {
            Err(AppError::Unauthorized("Reply token already used".into()))
        }
        result => result,
    }
}

pub(crate) async fn fence_reply_token_owners(
    db: &mongodb::Database,
    usage: &crate::models::reply_token_use::ReplyTokenUse,
    owner_id: &str,
    tx: &mut mongodb::ClientSession,
) -> AppResult<()> {
    use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};
    let key = db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! {"_id": &usage.api_key_id, "is_active": true})
        .session(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Unauthorized("Relay agent key is unavailable".into()))?;
    if !crate::services::key_service::client_keys::allowed(db, &key, Some(&mut *tx)).await? {
        return Err(AppError::Unauthorized(
            "Relay agent key is unavailable".into(),
        ));
    }
    super::erasure_admission::fence_in_session(db, owner_id, tx).await?;
    if key.user_id != owner_id {
        super::erasure_admission::fence_in_session(db, &key.user_id, tx).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::channel_conversation::COLLECTION_NAME as CONVERSATIONS;

    #[tokio::test]
    async fn reply_token_claim_respects_owner_erasure() {
        use crate::models::{
            api_key::{ApiKey, COLLECTION_NAME as API_KEYS},
            reply_token_use::{COLLECTION_NAME as TOKEN_USES, ReplyTokenUse},
            user::{COLLECTION_NAME as USERS, User, UserType},
        };
        use crate::test_utils::{connect_transaction_test_database, test_user};
        let db = connect_transaction_test_database("relay_reply_erasure").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let key_owner = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&owner, UserType::Person),
                test_user(&key_owner, UserType::Person),
            ])
            .await
            .unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(API_KEYS)
            .insert_one(
                doc! {"_id": &key_id, "user_id": &key_owner, "name": "Fixture",
                "key_prefix": "fixture", "key_hash": "fixture-hash", "scopes": "proxy",
                "is_active": true, "created_at": bson::DateTime::now()},
            )
            .await
            .unwrap();
        assert!(
            db.collection::<ApiKey>(API_KEYS)
                .find_one(doc! {"_id": &key_id})
                .await
                .unwrap()
                .is_some()
        );
        let use_token = || ReplyTokenUse {
            id: uuid::Uuid::new_v4().to_string(),
            exp_at: Utc::now() + chrono::Duration::minutes(1),
            api_key_id: key_id.clone(),
            conversation_id: "synthetic-conversation".into(),
            consumed_at: Utc::now(),
        };
        let first = use_token();
        consume_reply_token_use(&db, &first, &owner).await.unwrap();
        assert!(matches!(
            consume_reply_token_use(&db, &first, &owner).await,
            Err(AppError::Unauthorized(_))
        ));
        super::super::personal_erasure_service::ensure_indexes(&db)
            .await
            .unwrap();
        super::super::personal_erasure_service::accept(&db, &owner, &owner, None)
            .await
            .unwrap();
        let held = use_token();
        assert!(matches!(
            consume_reply_token_use(&db, &held, &owner).await,
            Err(AppError::Conflict(_))
        ));
        assert!(
            db.collection::<ReplyTokenUse>(TOKEN_USES)
                .find_one(doc! {"_id": &held.id})
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn native_event_id_uses_update_identity_and_rejects_invalid_telegram_ids() {
        assert_eq!(
            native_event_id("telegram", &serde_json::json!({"update_id": 101})),
            Some("101".into())
        );
        assert_eq!(
            native_event_id("telegram-new", &serde_json::json!({"update_id": 0})),
            Some("0".into())
        );
        assert_eq!(
            native_event_id("telegram", &serde_json::json!({"update_id": -1})),
            None
        );
        assert_eq!(
            native_event_id("telegram", &serde_json::json!({"update_id": "101"})),
            None
        );
        assert_eq!(
            native_event_id(
                "lark",
                &serde_json::json!({"header": {"event_id": "evt-1"}})
            ),
            Some("evt-1".into())
        );
    }

    #[tokio::test]
    async fn inbound_storage_persists_native_event_identity_atomically() {
        let db =
            crate::test_utils::connect_transaction_test_database("channel_relay_native_identity")
                .await;
        let inbound = InboundMessage {
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            platform_message_id: "77".into(),
            conversation_id: "-100".into(),
            conversation_type: "group".into(),
            sender_platform_id: "9009".into(),
            sender_display_name: Some("Ada".into()),
            content_type: "text".into(),
            text: Some("@helper_bot".into()),
            attachments: vec![],
            reply_to_platform_message_id: None,
            thread_id: None,
            raw_data: serde_json::json!({
                "update_id": 501,
                "message": {"message_id": 77, "chat": {"id": -100, "type": "supergroup"}}
            }),
        };
        let id = uuid::Uuid::new_v4().to_string();
        let stored = store_inbound_message_with_id(
            &db, "bot", "route", "owner", "telegram", &inbound, "agent", &id,
        )
        .await
        .unwrap();
        assert_eq!(stored.native_event_id.as_deref(), Some("501"));
        let persisted = db
            .collection::<ChannelMessage>(COLLECTION_NAME)
            .find_one(doc! {"_id": &id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(persisted.native_event_id.as_deref(), Some("501"));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn inbound_retry_lookup_is_scoped_to_bot_platform_and_direction() {
        let db = crate::test_utils::connect_transaction_test_database("channel_retry_scope").await;
        db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
            .insert_one(doc! {
                "_id": uuid::Uuid::new_v4().to_string(), "channel_bot_id": "bot-a",
                "platform": "whatsapp", "platform_message_id": "wamid.same", "direction": "inbound",
            })
            .await
            .unwrap();
        assert!(
            inbound_platform_message_exists(&db, "bot-a", "whatsapp", "wamid.same")
                .await
                .unwrap()
        );
        assert!(
            !inbound_platform_message_exists(&db, "bot-b", "whatsapp", "wamid.same")
                .await
                .unwrap()
        );
        assert!(
            !inbound_platform_message_exists(&db, "bot-a", "telegram", "wamid.same")
                .await
                .unwrap()
        );
        assert!(
            !inbound_platform_message_exists(&db, "bot-a", "whatsapp", "wamid.new")
                .await
                .unwrap()
        );
        db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
            .update_one(
                doc! { "channel_bot_id": "bot-a" },
                doc! { "$set": { "direction": "outbound" } },
            )
            .await
            .unwrap();
        assert!(
            !inbound_platform_message_exists(&db, "bot-a", "whatsapp", "wamid.same")
                .await
                .unwrap()
        );
    }

    #[test]
    fn hmac_signature_is_deterministic() {
        let key = b"test_api_key_hash";
        let body = b"{\"message_id\":\"abc\"}";
        let sig1 = compute_hmac_signature(key, body).unwrap();
        let sig2 = compute_hmac_signature(key, body).unwrap();
        assert_eq!(sig1, sig2);
        // HMAC-SHA256 produces 64-char hex string
        assert_eq!(sig1.len(), 64);
    }

    #[test]
    fn hmac_different_keys_different_signatures() {
        let body = b"same body";
        let sig_a = compute_hmac_signature(b"key_a", body).unwrap();
        let sig_b = compute_hmac_signature(b"key_b", body).unwrap();
        assert_ne!(sig_a, sig_b);
    }

    #[test]
    fn hmac_different_bodies_different_signatures() {
        let key = b"same_key";
        let sig_a = compute_hmac_signature(key, b"body_a").unwrap();
        let sig_b = compute_hmac_signature(key, b"body_b").unwrap();
        assert_ne!(sig_a, sig_b);
    }

    #[tokio::test]
    async fn outbound_message_for_api_key_returns_single_matching_outbound_message() {
        let Some(db) =
            crate::test_utils::connect_test_database("channel_relay_outbound_api_key_single").await
        else {
            eprintln!("skipping channel_relay service test: no local MongoDB available");
            return;
        };

        let now = Utc::now();
        let agent_api_key_id = uuid::Uuid::new_v4().to_string();
        let platform_message_id = "platform-single-message";
        let conversation = crate::models::channel_conversation::ChannelConversation {
            activity_callback: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            channel_bot_id: Some(uuid::Uuid::new_v4().to_string()),
            platform: "telegram".to_string(),
            platform_conversation_id: "chat-123".to_string(),
            platform_conversation_type: "private".to_string(),
            platform_sender_id: None,
            agent_api_key_id: agent_api_key_id.clone(),
            default_agent: false,
            allow_agent_initiated: false,
            is_active: true,
            last_message_at: None,
            created_at: now,
            updated_at: now,
        };
        db.collection::<crate::models::channel_conversation::ChannelConversation>(CONVERSATIONS)
            .insert_one(&conversation)
            .await
            .expect("insert conversation");

        let inserted = store_outbound_message(
            &db,
            conversation
                .channel_bot_id
                .as_deref()
                .expect("test conversation bot id"),
            &conversation.id,
            &conversation.user_id,
            "lark",
            &agent_api_key_id,
            None,
            Some(platform_message_id),
            Some(&conversation.platform_conversation_id),
            "text",
            None,
        )
        .await
        .expect("insert outbound message");

        let resolved =
            get_outbound_message_for_api_key(&db, &agent_api_key_id, platform_message_id, None)
                .await
                .expect("single match should resolve");
        assert_eq!(resolved.id, inserted.id);
        assert_eq!(resolved.platform, "lark");
        assert_eq!(
            resolved.platform_message_id.as_deref(),
            Some(platform_message_id)
        );
        assert_eq!(
            resolved.agent_api_key_id.as_deref(),
            Some(agent_api_key_id.as_str())
        );

        db.drop().await.expect("drop test database");
    }

    #[tokio::test]
    async fn late_meta_outbound_result_cannot_repopulate_erased_inbox() {
        let db = crate::test_utils::connect_transaction_test_database(
            "channel_relay_meta_erasure_fence",
        )
        .await;
        let bot_id = uuid::Uuid::new_v4().to_string();
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! {"_id": &bot_id, "platform": "instagram", "is_active": true})
            .await
            .unwrap();
        db.collection::<bson::Document>("channel_meta_erasure_fences")
            .insert_one(doc! {"_id": &bot_id, "requested_at": bson::DateTime::now()})
            .await
            .unwrap();
        let result = store_outbound_message(
            &db,
            &bot_id,
            "conversation",
            &owner,
            "instagram",
            "route-key",
            None,
            Some("late-provider-id"),
            Some("asset:sender"),
            "text",
            None,
        )
        .await;
        assert!(matches!(result, Err(AppError::Conflict(_))));
        assert_eq!(
            db.collection::<ChannelMessage>(COLLECTION_NAME)
                .count_documents(doc! {"channel_bot_id": &bot_id})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn outbound_message_for_api_key_conflicts_on_duplicate_matches() {
        let Some(db) =
            crate::test_utils::connect_test_database("channel_relay_outbound_api_key").await
        else {
            eprintln!("skipping channel_relay service test: no local MongoDB available");
            return;
        };

        let now = Utc::now();
        let agent_api_key_id = uuid::Uuid::new_v4().to_string();
        let other_agent_api_key_id = uuid::Uuid::new_v4().to_string();
        let platform_message_id = "platform-duplicate-message";
        let conversation = crate::models::channel_conversation::ChannelConversation {
            activity_callback: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            channel_bot_id: Some(uuid::Uuid::new_v4().to_string()),
            platform: "telegram".to_string(),
            platform_conversation_id: "chat-123".to_string(),
            platform_conversation_type: "private".to_string(),
            platform_sender_id: None,
            agent_api_key_id: agent_api_key_id.clone(),
            default_agent: false,
            allow_agent_initiated: false,
            is_active: true,
            last_message_at: None,
            created_at: now,
            updated_at: now,
        };
        db.collection::<crate::models::channel_conversation::ChannelConversation>(CONVERSATIONS)
            .insert_one(&conversation)
            .await
            .expect("insert conversation");

        store_outbound_message(
            &db,
            conversation
                .channel_bot_id
                .as_deref()
                .expect("test conversation bot id"),
            &conversation.id,
            &conversation.user_id,
            "lark",
            &agent_api_key_id,
            None,
            Some(platform_message_id),
            Some(&conversation.platform_conversation_id),
            "text",
            None,
        )
        .await
        .expect("insert first outbound message");
        store_outbound_message(
            &db,
            conversation
                .channel_bot_id
                .as_deref()
                .expect("test conversation bot id"),
            &conversation.id,
            &conversation.user_id,
            "lark",
            &agent_api_key_id,
            None,
            Some(platform_message_id),
            Some(&conversation.platform_conversation_id),
            "text",
            None,
        )
        .await
        .expect("insert duplicate outbound message");

        let err =
            get_outbound_message_for_api_key(&db, &agent_api_key_id, platform_message_id, None)
                .await
                .expect_err("duplicate matches should conflict");
        assert!(
            matches!(err, AppError::Conflict(msg) if msg.contains("Multiple outbound messages found"))
        );

        let err = get_outbound_message_for_api_key(
            &db,
            &other_agent_api_key_id,
            platform_message_id,
            None,
        )
        .await
        .expect_err("lookup should stay scoped to the requesting agent");
        assert!(matches!(err, AppError::NotFound(_)));

        db.drop().await.expect("drop test database");
    }

    async fn insert_telegram_conversation(
        db: &mongodb::Database,
        agent_api_key_id: &str,
        platform_conversation_id: &str,
        is_active: bool,
    ) -> crate::models::channel_conversation::ChannelConversation {
        let now = Utc::now();
        let conversation = crate::models::channel_conversation::ChannelConversation {
            activity_callback: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            channel_bot_id: Some(uuid::Uuid::new_v4().to_string()),
            platform: "telegram".to_string(),
            platform_conversation_id: platform_conversation_id.to_string(),
            platform_conversation_type: "private".to_string(),
            platform_sender_id: None,
            agent_api_key_id: agent_api_key_id.to_string(),
            default_agent: false,
            allow_agent_initiated: false,
            is_active,
            last_message_at: None,
            created_at: now,
            updated_at: now,
        };
        db.collection::<crate::models::channel_conversation::ChannelConversation>(CONVERSATIONS)
            .insert_one(&conversation)
            .await
            .expect("insert conversation");
        conversation
    }

    async fn store_telegram_reply(
        db: &mongodb::Database,
        conversation: &crate::models::channel_conversation::ChannelConversation,
        platform_conversation_id: &str,
        platform_message_id: &str,
    ) -> ChannelMessage {
        store_outbound_message(
            db,
            conversation
                .channel_bot_id
                .as_deref()
                .expect("test conversation bot id"),
            &conversation.id,
            &conversation.user_id,
            "telegram",
            &conversation.agent_api_key_id,
            None,
            Some(platform_message_id),
            Some(platform_conversation_id),
            "text",
            None,
        )
        .await
        .expect("insert outbound message")
    }

    #[tokio::test]
    async fn outbound_message_for_api_key_ignores_other_keys_colliding_rows() {
        let Some(db) =
            crate::test_utils::connect_test_database("channel_relay_outbound_cross_key").await
        else {
            eprintln!("skipping channel_relay service test: no local MongoDB available");
            return;
        };
        let own_key = uuid::Uuid::new_v4().to_string();
        let other_key = uuid::Uuid::new_v4().to_string();
        // Telegram numbers messages per chat, so another tenant's older reply
        // in a now-inactive conversation carries the same message ID.
        let other = insert_telegram_conversation(&db, &other_key, "chat-other", false).await;
        store_telegram_reply(&db, &other, "chat-other", "57").await;
        let own = insert_telegram_conversation(&db, &own_key, "chat-own", true).await;
        let own_reply = store_telegram_reply(&db, &own, "chat-own", "57").await;

        let resolved = get_outbound_message_for_api_key(&db, &own_key, "57", None)
            .await
            .expect("the caller's own reply should resolve");
        assert_eq!(resolved.id, own_reply.id);

        db.drop().await.expect("drop test database");
    }

    #[tokio::test]
    async fn outbound_message_for_api_key_requires_pin_for_same_key_collisions() {
        let Some(db) =
            crate::test_utils::connect_test_database("channel_relay_outbound_same_key").await
        else {
            eprintln!("skipping channel_relay service test: no local MongoDB available");
            return;
        };
        let key = uuid::Uuid::new_v4().to_string();
        // One wildcard route serves customers A and B, whose chats both
        // number the bot's reply 57.
        let route = insert_telegram_conversation(&db, &key, "*", true).await;
        let customer_a = store_telegram_reply(&db, &route, "chat-a", "57").await;
        let customer_b = store_telegram_reply(&db, &route, "chat-b", "57").await;

        let err = get_outbound_message_for_api_key(&db, &key, "57", None)
            .await
            .expect_err("an ambiguous platform message ID must not pick a row");
        assert!(matches!(err, AppError::Conflict(_)));

        let resolved = get_outbound_message_for_api_key(&db, &key, "57", Some(&customer_b.id))
            .await
            .expect("a pinned outbound row should resolve");
        assert_eq!(resolved.id, customer_b.id);
        assert_eq!(resolved.platform_conversation_id.as_deref(), Some("chat-b"));

        // A pin never widens the caller scope or detaches from the edited ID.
        let other_key = uuid::Uuid::new_v4().to_string();
        for (caller, platform_message_id) in [(other_key.as_str(), "57"), (key.as_str(), "58")] {
            let err = get_outbound_message_for_api_key(
                &db,
                caller,
                platform_message_id,
                Some(&customer_a.id),
            )
            .await
            .expect_err("an out-of-scope pin must not resolve");
            assert!(matches!(err, AppError::NotFound(_)));
        }

        db.drop().await.expect("drop test database");
    }

    #[test]
    fn callback_payload_serializes_to_json() {
        let payload = CallbackPayload {
            thread_context: None,
            activity: None,
            message_id: "msg-1".to_string(),
            correlation_id: String::new(),
            platform: "telegram".to_string(),
            reply_token: None,
            guest_access_token: None,
            agent: CallbackAgent {
                api_key_id: "key-1".to_string(),
                name: "test-agent".to_string(),
            },
            conversation: CallbackConversation {
                id: "conv-1".to_string(),
                platform_id: "12345".to_string(),
                conversation_type: "private".to_string(),
            },
            sender: CallbackSender {
                platform_id: "user-1".to_string(),
                display_name: Some("Alice".to_string()),
            },
            content: CallbackContent {
                content_type: "text".to_string(),
                text: Some("Hello".to_string()),
                attachments: vec![],
            },
            reply_to_message_id: None,
            reply_to_platform_message_id: None,
            thread_id: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            raw_platform_data: None,
        };

        // Captured legacy wire shape: no activity:null or content changes.
        assert_eq!(
            serde_json::to_string(&payload).unwrap(),
            r#"{"message_id":"msg-1","correlation_id":"","platform":"telegram","agent":{"api_key_id":"key-1","name":"test-agent"},"conversation":{"id":"conv-1","platform_id":"12345","type":"private"},"sender":{"platform_id":"user-1","display_name":"Alice"},"content":{"type":"text","text":"Hello"},"timestamp":"2026-01-01T00:00:00Z"}"#
        );
        let json = serde_json::to_value(&payload).unwrap();
        assert_eq!(json["message_id"], "msg-1");
        assert_eq!(json["correlation_id"], "");
        assert_eq!(json["agent"]["api_key_id"], "key-1");
        assert_eq!(json["conversation"]["type"], "private");
        assert_eq!(json["content"]["type"], "text");
        // Optional None fields should be absent
        assert!(json.get("reply_token").is_none());
        assert!(json.get("reply_to_message_id").is_none());
        assert!(json.get("thread_id").is_none());
    }

    #[test]
    fn callback_payload_includes_reply_token_when_present() {
        let payload = CallbackPayload {
            thread_context: None,
            activity: None,
            message_id: "msg-1".to_string(),
            correlation_id: String::new(),
            platform: "telegram".to_string(),
            reply_token: Some("reply-token".to_string()),
            guest_access_token: None,
            agent: CallbackAgent {
                api_key_id: "key-1".to_string(),
                name: "test-agent".to_string(),
            },
            conversation: CallbackConversation {
                id: "conv-1".to_string(),
                platform_id: "12345".to_string(),
                conversation_type: "private".to_string(),
            },
            sender: CallbackSender {
                platform_id: "user-1".to_string(),
                display_name: None,
            },
            content: CallbackContent {
                content_type: "text".to_string(),
                text: Some("Hello".to_string()),
                attachments: vec![],
            },
            reply_to_message_id: None,
            reply_to_platform_message_id: None,
            thread_id: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            raw_platform_data: None,
        };

        let json = serde_json::to_value(&payload).unwrap();
        assert_eq!(json["reply_token"], "reply-token");
    }

    #[test]
    fn callback_payload_omits_empty_attachments() {
        let content = CallbackContent {
            content_type: "text".to_string(),
            text: Some("Hi".to_string()),
            attachments: vec![],
        };
        let json = serde_json::to_value(&content).unwrap();
        // Empty attachments should be omitted
        assert!(json.get("attachments").is_none());
    }

    #[test]
    fn callback_payload_includes_nonempty_attachments() {
        let content = CallbackContent {
            content_type: "image".to_string(),
            text: None,
            attachments: vec![CallbackAttachment {
                download_url:
                    "https://nyxid.example/api/v1/channel-relay/messages/msg/attachments/0".into(),
                content_type: "image".to_string(),
                url: "https://example.com/photo.jpg".to_string(),
                platform_message_id: None,
                file_key: None,
                image_key: None,
                filename: Some("photo.jpg".to_string()),
                mime_type: Some("image/jpeg".to_string()),
                size_bytes: Some(1024),
            }],
        };
        let json = serde_json::to_value(&content).unwrap();
        let atts = json["attachments"].as_array().unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0]["content_type"], "image");
    }

    fn attachment_callback_fixture() -> (
        ChannelMessage,
        crate::models::channel_conversation::ChannelConversation,
        InboundMessage,
    ) {
        let now = Utc::now();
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
            id: "msg-attachment".to_string(),
            channel_bot_id: Some("bot-1".to_string()),
            conversation_id: "conv-1".to_string(),
            platform_conversation_id: Some("oc_chat".to_string()),
            user_id: "user-1".to_string(),
            direction: "inbound".to_string(),
            platform: "lark".to_string(),
            platform_message_id: Some("om_file_msg".to_string()),
            native_event_id: None,
            sender_platform_id: Some("ou_file_user".to_string()),
            sender_display_name: None,
            content_type: "file".to_string(),
            thread_id: None,
            agent_api_key_id: Some("key-1".to_string()),
            callback_status: Some("pending".to_string()),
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
        let conversation = crate::models::channel_conversation::ChannelConversation {
            activity_callback: None,
            id: "conv-1".to_string(),
            user_id: "user-1".to_string(),
            channel_bot_id: Some("bot-1".to_string()),
            platform: "lark".to_string(),
            platform_conversation_id: "oc_chat".to_string(),
            platform_conversation_type: "private".to_string(),
            platform_sender_id: None,
            agent_api_key_id: "key-1".to_string(),
            default_agent: false,
            allow_agent_initiated: false,
            is_active: true,
            last_message_at: None,
            created_at: now,
            updated_at: now,
        };
        let inbound = InboundMessage {
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            platform_message_id: "om_file_msg".to_string(),
            conversation_id: "oc_chat".to_string(),
            conversation_type: "private".to_string(),
            sender_platform_id: "ou_file_user".to_string(),
            sender_display_name: None,
            content_type: "file".to_string(),
            text: None,
            attachments: vec![crate::services::channel_platform::InboundAttachment {
                content_type: "file".to_string(),
                url: "https://open.larksuite.com/open-apis/im/v1/messages/om_file_msg/resources/file_v3_abcdef?type=file".to_string(),
                platform_message_id: Some("om_file_msg".to_string()),
                file_key: Some("file_v3_abcdef".to_string()),
                image_key: None,
                filename: Some("invoice.pdf".to_string()),
                mime_type: None,
                size_bytes: Some(4096),
            }],
            reply_to_platform_message_id: None,
            thread_id: None,
            raw_data: serde_json::json!({ "event": "fixture" }),
        };

        (message, conversation, inbound)
    }

    #[tokio::test]
    async fn long_inbound_text_survives_lark_callback_and_history_reports_length() {
        use crate::services::channel_adapters::lark::LarkFamilyAdapter;
        use crate::services::channel_platform::PlatformAdapter;
        use crate::services::provider_token_exchange_service::TokenExchangeCache;
        use serde_json::json;
        let cache = std::sync::Arc::new(TokenExchangeCache::new());
        let (_, conversation, _) = attachment_callback_fixture();
        for adapter in [
            LarkFamilyAdapter::lark(cache.clone()),
            LarkFamilyAdapter::feishu(cache),
        ] {
            for chars in [12, 1000, 2000, 5000, 6000, 10_000] {
                let pattern = "正文🦉e\u{301}\nhttps://example.org/\n```rs\n\"\\\n```\n";
                let text: String = pattern.chars().cycle().take(chars).collect();
                let body = json!({"schema":"2.0","header":{"event_type":"im.message.receive_v1"},
                    "event":{"sender":{"sender_id":{"open_id":"ou_sender"}},
                    "message":{"message_id":"om_long","chat_id":"oc_group","chat_type":"group",
                    "message_type":"text","content":json!({"text":text}).to_string()}}});
                let parsed = adapter
                    .parse_inbound(&serde_json::to_vec(&body).unwrap())
                    .await
                    .unwrap();
                let inbound = &parsed[0];
                let message = inbound_metadata(
                    "bot",
                    &conversation.id,
                    "owner",
                    adapter.platform_id(),
                    inbound,
                    "key",
                    "source",
                );
                let callback = build_callback_payload(
                    &message,
                    &conversation,
                    "key",
                    "agent",
                    inbound,
                    None,
                    "https://nyxid.example",
                );
                let callback = serde_json::to_value(callback).unwrap();
                assert!(callback["content"]["text"].as_str() == Some(&text));
                let stored = bson::to_document(&message).unwrap();
                assert!(!stored.contains_key("text"));
                let history = crate::handlers::channel_relay::message_to_item(
                    &bson::from_document(stored).unwrap(),
                    "https://nyxid.example",
                );
                let history = serde_json::to_value(history).unwrap();
                assert!(history.get("text").is_none());
                let expected = json!({"original_bytes":text.len(), "truncated":false});
                assert_eq!(history["text_completeness"], expected);
                assert!(callback["content"].get("text_completeness").is_none());
            }
        }
    }

    #[test]
    fn build_callback_payload_uses_actual_inbound_conversation_context() {
        for (platform, configured_type, actual_type, is_default) in [
            ("lark", "private", "group", true),
            ("telegram", "private", "group", true),
            ("lark", "group", "private", false),
            ("telegram", "channel", "private", false),
            ("lark", "private", "channel", true),
            ("telegram", "private", "private", false),
        ] {
            let (mut message, mut conversation, mut inbound) = attachment_callback_fixture();
            message.platform = platform.to_string();
            conversation.platform = platform.to_string();
            conversation.platform_conversation_type = configured_type.to_string();
            conversation.default_agent = is_default;
            conversation.platform_conversation_id = if is_default { "*" } else { "oc_chat" }.into();
            inbound.conversation_type = actual_type.to_string();
            inbound.thread_id = Some("topic-42".into());
            inbound.reply_to_platform_message_id = Some("parent-17".into());
            inbound.raw_data = if platform == "lark" {
                serde_json::json!({"event": {"message": {
                    "mentions": [{"key": "@_user_1", "id": {"open_id": "ou_target"}, "name": "Helper"}]
                }}})
            } else {
                serde_json::json!({"message": {
                    "text": "😀 @HelperBot",
                    "entities": [{"type": "mention", "offset": 3, "length": 10}],
                    "message_thread_id": 42
                }})
            };

            let payload = build_callback_payload(
                &message,
                &conversation,
                "key-1",
                "agent",
                &inbound,
                Some("reply-token".into()),
                "https://nyxid.example",
            );
            assert_eq!(
                payload.conversation.conversation_type, actual_type,
                "{platform}: configured {configured_type}, actual {actual_type}"
            );
            assert_eq!(payload.conversation.platform_id, inbound.conversation_id);
            assert_eq!(payload.conversation.id, conversation.id);
            assert_eq!(payload.agent.api_key_id, "key-1");
            assert_eq!(payload.sender.platform_id, inbound.sender_platform_id);
            assert_eq!(payload.thread_id, inbound.thread_id);
            assert_eq!(
                payload.reply_to_platform_message_id,
                inbound.reply_to_platform_message_id
            );
            assert_eq!(payload.reply_token.as_deref(), Some("reply-token"));
            assert_eq!(payload.raw_platform_data.as_ref(), Some(&inbound.raw_data));
            assert_eq!(
                payload.content.attachments[0].file_key.as_deref(),
                Some("file_v3_abcdef")
            );
        }
    }

    #[test]
    fn build_callback_payload_preserves_provider_attachment_handles() {
        let (message, conversation, inbound) = attachment_callback_fixture();

        let payload = build_callback_payload(
            &message,
            &conversation,
            "key-1",
            "agent",
            &inbound,
            None,
            "https://nyxid.example",
        );
        let json = serde_json::to_value(&payload).expect("serialize callback payload");
        let attachment = &json["content"]["attachments"][0];
        assert_eq!(
            attachment["download_url"],
            format!(
                "https://nyxid.example/api/v1/channel-relay/messages/{}/attachments/0",
                message.id
            )
        );

        assert_eq!(attachment["content_type"], "file");
        assert_eq!(attachment["platform_message_id"], "om_file_msg");
        assert_eq!(attachment["file_key"], "file_v3_abcdef");
        assert!(attachment.get("image_key").is_none());
        assert_eq!(attachment["filename"], "invoice.pdf");
    }

    #[test]
    fn callback_payload_reports_the_messages_own_chat_type() {
        let now = Utc::now();
        let mut message = inbound_metadata(
            "bot-1",
            "route-1",
            "user-1",
            "lark",
            &InboundMessage {
                embedded_attachments: Vec::new(),
                embedded_attachments_omitted: 0,
                platform_message_id: "om_group".to_string(),
                conversation_id: "oc_group".to_string(),
                conversation_type: "group".to_string(),
                sender_platform_id: "ou_bob".to_string(),
                sender_display_name: None,
                content_type: "text".to_string(),
                text: Some("hi".to_string()),
                attachments: vec![],
                reply_to_platform_message_id: None,
                thread_id: None,
                raw_data: serde_json::json!({}),
            },
            "key-1",
            "msg-group",
        );
        // A default route created for private chats answers a group message.
        let route = crate::models::channel_conversation::ChannelConversation {
            activity_callback: None,
            id: "route-1".to_string(),
            user_id: "user-1".to_string(),
            channel_bot_id: Some("bot-1".to_string()),
            platform: "lark".to_string(),
            platform_conversation_id: "*".to_string(),
            platform_conversation_type: "private".to_string(),
            platform_sender_id: None,
            agent_api_key_id: "key-1".to_string(),
            default_agent: true,
            allow_agent_initiated: false,
            is_active: true,
            last_message_at: None,
            created_at: now,
            updated_at: now,
        };
        let group = InboundMessage {
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            platform_message_id: "om_group".to_string(),
            conversation_id: "oc_group".to_string(),
            conversation_type: "group".to_string(),
            sender_platform_id: "ou_bob".to_string(),
            sender_display_name: None,
            content_type: "text".to_string(),
            text: Some("hi".to_string()),
            attachments: vec![],
            reply_to_platform_message_id: None,
            thread_id: None,
            raw_data: serde_json::json!({}),
        };
        let payload = build_callback_payload(
            &message,
            &route,
            "key-1",
            "agent",
            &group,
            None,
            "https://nyx.example",
        );
        assert_eq!(payload.conversation.conversation_type, "group");
        assert_eq!(payload.conversation.platform_id, "oc_group");
        assert!(
            serde_json::to_value(&payload)
                .unwrap()
                .get("thread_context")
                .is_none(),
            "legacy callbacks omit the additive metadata field"
        );
        let facts = crate::models::channel_thread::ChannelThreadFacts {
            version: 1,
            kind: crate::models::channel_thread::ThreadKind::Native,
            chat_id: "oc_group".into(),
            message_id: "om_group".into(),
            root_id: Some("om_root".into()),
            ..Default::default()
        };
        message.thread_context = Some(facts.clone());
        let mut untrusted = group.clone();
        untrusted.raw_data = serde_json::json!({"thread_context": {"root_id": "wrong-root"}});
        let payload = build_callback_payload(
            &message,
            &route,
            "key-1",
            "agent",
            &untrusted,
            None,
            "https://nyx.example",
        );
        assert_eq!(payload.thread_context, Some(facts));
        assert_eq!(
            serde_json::to_value(&payload).unwrap()["thread_context"]["root_id"],
            "om_root",
            "only stored normalized facts populate the signed callback field"
        );
        // An adapter that does not say keeps the route's type.
        let unknown = InboundMessage {
            conversation_type: String::new(),
            ..group
        };
        let payload = build_callback_payload(
            &message,
            &route,
            "key-1",
            "agent",
            &unknown,
            None,
            "https://nyx.example",
        );
        assert_eq!(payload.conversation.conversation_type, "private");
    }

    // ─── forward_to_agent HTTP behavior ───
    //
    // Per ADR-013 / NyxID#221: only 202 is a success, 200+body is tolerated
    // but the body is ignored. Non-2xx returns ChannelRelayFailed.

    fn test_payload() -> CallbackPayload {
        CallbackPayload {
            thread_context: None,
            activity: None,
            message_id: "msg-test".to_string(),
            correlation_id: String::new(),
            platform: "device".to_string(),
            reply_token: None,
            guest_access_token: None,
            agent: CallbackAgent {
                api_key_id: "key-1".to_string(),
                name: "test-agent".to_string(),
            },
            conversation: CallbackConversation {
                id: "conv-1".to_string(),
                platform_id: "household-1".to_string(),
                conversation_type: "device".to_string(),
            },
            sender: CallbackSender {
                platform_id: "camera".to_string(),
                display_name: None,
            },
            content: CallbackContent {
                content_type: "person_detected".to_string(),
                text: Some("{}".to_string()),
                attachments: vec![],
            },
            reply_to_message_id: None,
            reply_to_platform_message_id: None,
            thread_id: None,
            timestamp: "2026-04-08T12:00:00Z".to_string(),
            raw_platform_data: None,
        }
    }

    fn test_app_config() -> crate::config::AppConfig {
        // Only fields touched by forward_to_agent matter. The rest are
        // padded with safe defaults to construct a complete AppConfig.
        crate::config::AppConfig {
            crash_reporting: Default::default(),
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: false,
            resource_request_proof_enabled: false,
            port: 0,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            base_url: "http://localhost".to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "http://localhost".to_string(),
            cors_allowed_origins: vec![],
            csrf_trusted_origins: vec![],
            database_url: String::new(),
            database_max_connections: 1,
            database_stall_restart_enabled: true,
            environment: "test".to_string(),
            jwt_private_key_path: String::new(),
            jwt_public_key_path: String::new(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: "test".to_string(),
            jwt_access_ttl_secs: 900,
            jwt_relay_reply_ttl_secs: 1800,
            jwt_relay_callback_ttl_secs: 300,
            jwt_relay_access_ttl_secs: 300,
            jwt_assistant_forward_ttl_secs: 300,
            jwt_refresh_ttl_secs: 604800,
            release_integrity_manifest_url: None,
            credential_accept_dist_dir: "frontend/dist/credential-accept".to_string(),
            google_client_id: None,
            google_client_secret: None,
            github_client_id: None,
            github_client_secret: None,
            apple_client_id: None,
            apple_team_id: None,
            apple_key_id: None,
            apple_private_key_path: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
            smtp_from_address: None,
            encryption_key: None,
            encryption_key_previous: None,
            allow_legacy_record_reads: true,
            contextual_record_writes: true,
            rate_limit_per_second: 10,
            rate_limit_burst: 30,
            rate_limit_per_ip_per_second: 30,
            cma_creation_outcome_epoch: None,
            platform_service_rate_limit_per_second: 2,
            platform_service_rate_limit_burst: 10,
            trusted_proxy_ips: vec![],
            rate_limit_exempt_ips: vec![],
            mtls_client_cert_header: None,
            broker_require_sender_constraint: false,
            broker_require_admin_capability: false,
            hmac_keyset_path: None,
            cli_pairing_hmac_key: None,
            audit_chain_hmac_key: None,
            billing_ledger_hmac_key: None,
            billing_exact_cutover_drained: false,
            chain_verify_interval_secs: 0,
            sa_token_ttl_secs: 3600,
            telemetry_dsn: None,
            telemetry_host: None,
            share_analytics: false,
            cookie_domain: None,
            browser_sso: Default::default(),
            telegram_bot_token: None,
            telegram_webhook_secret: None,
            telegram_webhook_url: None,
            telegram_bot_username: None,
            openai_apps_challenge_token: None,
            approval_expiry_interval_secs: 5,
            connect_link_expiry_sweep_interval_secs: 60,
            agent_key_login_sweep_interval_secs: 60,
            oauth_refresh_sweep_interval_secs: 600,
            oauth_refresh_sweep_window_secs: 900,
            connection_expiry_notifications: true,
            fcm_service_account_path: None,
            fcm_project_id: None,
            apns_key_path: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: None,
            android_app_package: None,
            android_app_sha256_cert_fingerprints: Vec::new(),
            mobile_app_return_schemes: Vec::new(),
            mobile_social_redirect_uris: Vec::new(),
            apns_sandbox: true,
            key_provider: "local".to_string(),
            aws_kms_key_arn: None,
            aws_kms_key_arn_previous: None,
            gcp_kms_key_name: None,
            gcp_kms_key_name_previous: None,
            instance_name: "test-backend".to_string(),
            automation_continuation_v2_enabled: false,
            security_rollout: Default::default(),
            admin_mfa_enforcement: Default::default(),
            auth_verification_legacy_cutoff_at: None,
            internal_bind_addr: "127.0.0.1:3002".to_string(),
            metrics_bind_addr: None,
            internal_advertise_url: "http://127.0.0.1:3002".to_string(),
            internal_dispatch_hmac_key: None,
            internal_auth_max_skew_secs: 30,
            internal_nonce_ttl_secs: 120,
            internal_duplex_handshake_timeout_secs: 5,
            node_owner_lease_ttl_secs: 90,
            node_owner_lease_renew_secs: 30,
            cluster_lease_ttl_secs: 30,
            cluster_lease_renew_secs: 10,
            cluster_slot_ttl_secs: 30,
            cluster_slot_renew_secs: 10,
            mcp_notification_poll_interval_ms: 250,
            mcp_notification_ttl_secs: 86_400,
            node_heartbeat_interval_secs: 30,
            node_heartbeat_timeout_secs: 90,
            node_proxy_timeout_secs: 30,
            node_registration_token_ttl_secs: 3600,
            node_pending_credential_ttl_secs: 86_400,
            node_max_per_user: 10,
            node_max_ws_connections: 100,
            node_max_stream_duration_secs: 300,
            node_hmac_signing_enabled: true,
            zoho_lark_transfer_prerelease_drained: false,
            proxy_max_body_size: 100 * 1024 * 1024,
            llm_max_body_size: 10 * 1024 * 1024,
            proxy_stream_idle_timeout_secs: 60,
            ssh_max_sessions_per_user: 4,
            ssh_connect_timeout_secs: 10,
            ssh_max_tunnel_duration_secs: 3600,
            ws_passthrough_max_connections: 200,
            public_proxy_max_body_size:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_MAX_BODY_SIZE,
            public_proxy_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE,
            public_mcp_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_MCP_RATE_LIMIT_PER_MINUTE,
            channel_relay_callback_timeout_secs: 5,
            channel_poll_interval_secs: 30,
            channel_relay_max_bots_per_user: 5,
            channel_relay_message_ttl_days: 30,
            channel_media_max_bytes: 20 * 1024 * 1024,
            channel_relay_edit_rate_limit_per_second: 10,
            channel_relay_edit_rate_limit_burst: 20,
            channel_relay_initiate_rate_limit_per_second: 1,
            channel_relay_initiate_rate_limit_burst: 5,
            channel_event_rate_limit_per_second: 100,
            channel_event_rate_limit_burst: 200,
            channel_event_dedup_ttl_secs: 300,
            trigger_rate_limit_per_second: 10,
            trigger_rate_limit_burst: 20,
            trigger_payload_max_bytes: 256 * 1024,
            trigger_delivery_retention_hours: 72,
            oracle_task_retention_days: 30,
            cloud_response_cache_ttl_secs: 0,
            cloud_response_cache_max_entry_bytes: 1024 * 1024,
            cloud_response_cache_max_entries: 256,
            billing_enabled: false,
            sandbox_usage: Default::default(),
            billing_allocations_enabled: false,
            billing_stripe_purchases: None,
            billing_stripe_checkout_buyer_details: false,
            billing_country_tax: Default::default(),
            lago_api_url: None,
            lago_wallet_transfer_v1: false,
            lago_api_key: None,
            lago_plan_code: "starter".to_string(),
            lago_payment_provider_code: None,
            lago_webhook_secret: None,
            billing_fx_max_age_days: 90,
            billing_sg_gst_tax_codes: vec!["sg_gst_9".into()],
            billing_sg_entity_codes: vec![],
            lago_file_origin_allowlist: vec![],
            billing_reconcile_interval_secs: 300,
            billing_rate_cache_ttl_secs: 900,
            billing_reservation_abandon_secs: 600,
            billing_default_overdraft_cap_credits: 0,
            billing_fail_closed: false,
            billing_resale_enabled: false,
            email_auth_enabled: false,
            auto_verify_email: false,
        }
    }

    fn test_jwt_keys() -> crate::crypto::jwt::JwtKeys {
        // Reuse the process-wide cached test keypair so this module's
        // 11 callers don't each pay a fresh RSA keygen.
        crate::test_utils::cached_test_jwt_keys()
    }

    #[derive(Clone, Debug)]
    struct CapturedCallbackRequest {
        headers: axum::http::HeaderMap,
        body: Vec<u8>,
    }

    /// Spin up a minimal axum mock server that returns the given status code
    /// and optional body. Returns the callback URL to POST to and captured
    /// callback requests.
    async fn spawn_mock_callback(
        status: u16,
        body: Option<&'static str>,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        std::sync::Arc<tokio::sync::Mutex<Vec<CapturedCallbackRequest>>>,
    ) {
        use axum::{Router, body::Bytes, http::HeaderMap, http::StatusCode, routing::post};
        use tokio::net::TcpListener;

        let code = StatusCode::from_u16(status).unwrap();
        let body = body.unwrap_or("");
        let captured = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let captured_for_route = captured.clone();

        let app = Router::new().route(
            "/callback",
            post(move |headers: HeaderMap, request_body: Bytes| {
                let captured = captured_for_route.clone();
                async move {
                    captured.lock().await.push(CapturedCallbackRequest {
                        headers,
                        body: request_body.to_vec(),
                    });
                    (code, body)
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/callback"), server, captured)
    }

    async fn captured_request(
        captured: &std::sync::Arc<tokio::sync::Mutex<Vec<CapturedCallbackRequest>>>,
    ) -> CapturedCallbackRequest {
        captured
            .lock()
            .await
            .first()
            .expect("callback request captured")
            .clone()
    }

    fn header_value<'a>(headers: &'a axum::http::HeaderMap, name: &str) -> &'a str {
        headers
            .get(name)
            .unwrap_or_else(|| panic!("{name} header should be present"))
            .to_str()
            .unwrap_or_else(|_| panic!("{name} header should be valid UTF-8"))
    }

    #[test]
    fn callback_disposition_is_closed_bounded_and_codes_only() {
        assert_eq!(
            parse_callback_disposition(
                br#"{"status":"accepted","event_id":"discard","conversation_id":"discard"}"#
            ),
            CallbackDisposition::Accepted
        );
        for reason in [
            "content_unsupported",
            "attachment_unsupported",
            "group_not_addressed",
            "thread_evidence_unavailable",
            "platform_verifier_unavailable",
        ] {
            let body = format!(r#"{{"status":"refused","reason":"{reason}"}}"#);
            let disposition = parse_callback_disposition(body.as_bytes());
            assert!(matches!(disposition, CallbackDisposition::Refused { .. }));
            assert_eq!(serde_json::to_value(disposition).unwrap()["reason"], reason);
        }
        for body in [
            "",
            "{",
            r#"{"status":"refused","reason":"secret prose"}"#,
            r#"{"status":"accepted","body":"private text"}"#,
            r#"{"status":"accepted","reason":"group_not_addressed"}"#,
            r#"{"status":"accepted","status":"refused"}"#,
            r#"{"status":"unexpected"}"#,
            r#"{"status":"refused"}"#,
        ] {
            assert_eq!(
                parse_callback_disposition(body.as_bytes()),
                CallbackDisposition::Unknown,
                "{body}"
            );
        }
        let oversized = format!(
            r#"{{"status":"accepted","event_id":"{}"}}"#,
            "x".repeat(CALLBACK_DISPOSITION_MAX_BYTES)
        );
        assert_eq!(
            parse_callback_disposition(oversized.as_bytes()),
            CallbackDisposition::Unknown
        );
        let parsed = parse_callback_disposition(
            br#"{"status":"accepted","event_id":"do-not-store","conversation_id":"do-not-store"}"#,
        );
        assert_eq!(
            serde_json::to_value(parsed).unwrap(),
            serde_json::json!({"status":"accepted"})
        );
    }

    #[tokio::test]
    async fn callback_disposition_reads_202_and_limits_chunked_bodies() {
        use axum::{
            Router,
            body::{Body, Bytes},
            http::StatusCode,
            routing::post,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route("/accepted", post(|| async {
            (StatusCode::ACCEPTED, r#"{"status":"accepted","event_id":"event","conversation_id":"conversation"}"#)
        })).route("/refused", post(|| async {
            (StatusCode::ACCEPTED, r#"{"status":"refused","reason":"content_unsupported"}"#)
        })).route("/oversized", post(|| async {
            // No Content-Length: the reader must cap bytes as chunks arrive.
            (StatusCode::ACCEPTED, Body::from_stream(futures::stream::iter([
                Ok::<_, std::io::Error>(Bytes::from(vec![b' '; 1500])),
                Ok(Bytes::from(vec![b' '; 1500])),
            ])))
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        for (path, expected) in [
            ("accepted", CallbackDisposition::Accepted),
            (
                "refused",
                CallbackDisposition::Refused {
                    reason: CallbackRefusal::ContentUnsupported,
                },
            ),
            ("oversized", CallbackDisposition::Unknown),
        ] {
            let delivery = forward_to_agent(
                Ok(client.post(format!("http://{address}/{path}"))),
                &config,
                &keys,
                test_payload(),
                "key",
                "hash",
                None,
            )
            .await;
            assert!(delivery.result.is_ok());
            assert_eq!(delivery.http_status, Some(202));
            assert_eq!(delivery.disposition, Some(expected));
        }
        server.abort();
    }

    #[tokio::test]
    async fn callback_disposition_persists_no_response_body_and_legacy_rows_still_load() {
        let db = crate::test_utils::connect_test_database("callback_disposition_codes")
            .await
            .expect("MongoDB required");
        let (message, _, _) = attachment_callback_fixture();
        let mut legacy = mongodb::bson::to_document(&message).unwrap();
        legacy.remove("callback_disposition");
        let restored: ChannelMessage = mongodb::bson::from_document(legacy.clone()).unwrap();
        assert!(restored.callback_disposition.is_none());
        db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
            .insert_one(legacy)
            .await
            .unwrap();
        let disposition = parse_callback_disposition(
            br#"{"status":"accepted","event_id":"private-id","conversation_id":"private-id"}"#,
        );
        record_callback_disposition(&db, &message.id, &disposition)
            .await
            .unwrap();
        let stored = db
            .collection::<mongodb::bson::Document>(COLLECTION_NAME)
            .find_one(doc! {"_id": &message.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.get_document("callback_disposition").unwrap(),
            &doc! {"status":"accepted"}
        );
        assert!(!format!("{stored:?}").contains("private-id"));
        assert_eq!(
            get_message(&db, &message.id)
                .await
                .unwrap()
                .callback_disposition,
            Some(CallbackDisposition::Accepted)
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn forward_to_agent_accepts_202() {
        let (url, server, _captured) = spawn_mock_callback(202, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;
        assert!(delivery.result.is_ok());
        assert_eq!(delivery.http_status, Some(202));
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_emits_dual_signatures() {
        let (url, server, captured) = spawn_mock_callback(202, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();

        let mut payload = test_payload();
        let long_message = "文🦉".repeat(3000);
        payload.content.text = Some(long_message.clone());
        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            payload,
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;

        assert!(delivery.result.is_ok());
        let request = captured_request(&captured).await;
        assert!(!header_value(&request.headers, "X-NyxID-Signature").is_empty());
        assert!(!header_value(&request.headers, "X-NyxID-Callback-Token").is_empty());
        assert_eq!(
            header_value(&request.headers, "X-NyxID-Text-Original-Bytes"),
            long_message.len().to_string()
        );
        assert_eq!(
            header_value(&request.headers, "X-NyxID-Text-Truncated"),
            "false"
        );
        let wire: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert!(wire["content"]["text"].as_str() == Some(long_message.as_str()));
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_callback_token_validates_via_jwks() {
        let (url, server, captured) = spawn_mock_callback(202, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let payload = test_payload();
        let expected_message_id = payload.message_id.clone();
        let expected_platform = payload.platform.clone();

        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            payload,
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;

        assert!(delivery.result.is_ok());
        let request = captured_request(&captured).await;
        let token = header_value(&request.headers, "X-NyxID-Callback-Token");
        let claims = crate::crypto::jwt::validate_relay_callback_token(&keys, &config, token)
            .expect("callback token should validate");
        assert_eq!(claims.aud, crate::crypto::jwt::RELAY_CALLBACK_AUDIENCE);
        assert_eq!(
            claims.token_type,
            crate::crypto::jwt::RELAY_CALLBACK_TOKEN_TYPE
        );
        assert_eq!(claims.api_key_id, "key-1");
        assert_eq!(claims.message_id, expected_message_id);
        assert_eq!(claims.platform, expected_platform);
        assert_eq!(claims.exp - claims.iat, config.jwt_relay_callback_ttl_secs);
        assert_eq!(claims.iss, config.jwt_issuer);
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_body_sha256_matches_wire_bytes() {
        let (url, server, captured) = spawn_mock_callback(202, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let api_key_hash = "test_api_key_hash";

        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            api_key_hash,
            None,
        )
        .await;

        assert!(delivery.result.is_ok());
        let request = captured_request(&captured).await;
        let token = header_value(&request.headers, "X-NyxID-Callback-Token");
        let signature = header_value(&request.headers, "X-NyxID-Signature");
        let claims = crate::crypto::jwt::validate_relay_callback_token(&keys, &config, token)
            .expect("callback token should validate");
        assert_eq!(
            claims.body_sha256,
            hex::encode(Sha256::digest(&request.body))
        );
        assert_eq!(
            signature,
            compute_hmac_signature(api_key_hash.as_bytes(), &request.body).unwrap()
        );
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_correlation_id_equals_jti() {
        let (url, server, captured) = spawn_mock_callback(202, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();

        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;

        assert!(delivery.result.is_ok());
        let request = captured_request(&captured).await;
        let token = header_value(&request.headers, "X-NyxID-Callback-Token");
        let claims = crate::crypto::jwt::validate_relay_callback_token(&keys, &config, token)
            .expect("callback token should validate");
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body["correlation_id"].as_str().expect("correlation_id"),
            claims.jti
        );
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_body_sha256_rejects_logically_equivalent_different_bytes() {
        let (url, server, captured) = spawn_mock_callback(202, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();

        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;

        assert!(delivery.result.is_ok());
        let request = captured_request(&captured).await;
        let token = header_value(&request.headers, "X-NyxID-Callback-Token");
        let claims = crate::crypto::jwt::validate_relay_callback_token(&keys, &config, token)
            .expect("callback token should validate");
        let parsed_body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let pretty_body = serde_json::to_vec_pretty(&parsed_body).unwrap();
        let pretty_hash = hex::encode(Sha256::digest(&pretty_body));

        assert_eq!(
            claims.body_sha256,
            hex::encode(Sha256::digest(&request.body))
        );
        assert_ne!(claims.body_sha256, pretty_hash);
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_ignores_200_body() {
        // Legacy 200+body replies must be tolerated but the body is dropped.
        let (url, server, _captured) =
            spawn_mock_callback(200, Some(r#"{"reply": {"text": "ignored"}}"#)).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;
        assert!(
            delivery.result.is_ok(),
            "200 must be tolerated, got {delivery:?}"
        );
        assert_eq!(delivery.http_status, Some(200));
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_returns_error_on_500() {
        let (url, server, _captured) = spawn_mock_callback(500, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;
        assert!(matches!(
            delivery.result,
            Err(AppError::ChannelRelayFailed(_))
        ));
        assert_eq!(delivery.http_status, Some(500));
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_returns_error_on_404() {
        let (url, server, _captured) = spawn_mock_callback(404, None).await;
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let delivery = forward_to_agent(
            Ok(client.post(&url)),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;
        assert!(matches!(
            delivery.result,
            Err(AppError::ChannelRelayFailed(_))
        ));
        assert_eq!(delivery.http_status, Some(404));
        server.abort();
    }

    #[tokio::test]
    async fn forward_to_agent_transport_error_has_no_status() {
        // Unreachable target: port 1 is reserved and should not be listening.
        let client = reqwest::Client::new();
        let config = test_app_config();
        let keys = test_jwt_keys();
        let delivery = forward_to_agent(
            Ok(client.post("http://127.0.0.1:1/callback")),
            &config,
            &keys,
            test_payload(),
            "key-1",
            "test_api_key_hash",
            None,
        )
        .await;
        assert!(matches!(
            delivery.result,
            Err(AppError::ChannelRelayFailed(_))
        ));
        assert_eq!(delivery.http_status, None);
    }
}

//! Telegram platform adapter for the Channel Bot Relay system.
//!
//! Implements [`PlatformAdapter`] to normalize Telegram Bot API webhooks into
//! the platform-agnostic [`InboundMessage`] format and send replies via the
//! Telegram `sendMessage` endpoint.

const UNREACHABLE_TARGET_MARKERS: &[&str] = &[
    "bot can't initiate conversation with a user",
    "chat not found",
    "bot was blocked by the user",
    "bot was kicked",
    "user is deactivated",
    "message to edit not found",
    "message can't be edited",
];

#[path = "telegram_thread.rs"]
mod thread;

use crate::services::channel_media_service as media;
use crate::services::channel_platform::{FetchedMedia, MediaCapabilities, MediaKind};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::errors::{AppError, AppResult};
use crate::models::channel_bot::ChannelBot;
use crate::services::channel_platform::{
    BotIdentity, InboundAttachment, InboundMessage, OutboundEdit, OutboundReply, PlatformAdapter,
};

const TELEGRAM_API_BASE: &str = "https://api.telegram.org/bot";

/// Header name Telegram uses to pass the webhook secret token for verification.
const SECRET_HEADER: &str = "x-telegram-bot-api-secret-token";

/// Telegram platform adapter.
///
/// Stateless -- all state lives in the [`ChannelBot`] document and the Telegram
/// API itself.
/// Edits use Markdown and are subject to Telegram's 48-hour edit window for
/// ordinary bot messages.
pub struct TelegramAdapter {
    base_url: String,
    file_base_url: String,
}

impl TelegramAdapter {
    pub fn new() -> Self {
        Self {
            base_url: TELEGRAM_API_BASE.to_string(),
            file_base_url: "https://api.telegram.org/file/bot".into(),
        }
    }
}

impl TelegramAdapter {
    /// Send an already-built payload without changing its route or controls.
    /// Manager sends and relay sends intentionally use different wire shapes.
    pub(crate) fn send_text_body<'a>(
        &'a self,
        http: &'a reqwest::Client,
        bot_token: &'a str,
        mut body: serde_json::Value,
    ) -> futures::future::BoxFuture<'a, AppResult<Option<String>>> {
        // Preserve the old async-trait boxing boundary for manager callers.
        Box::pin(async move {
            let url = format!("{}{bot_token}/sendMessage", self.base_url);
            let mut fallback = crate::services::telegram_formatting::already_fell_back();
            if fallback {
                body.as_object_mut().unwrap().remove("entities");
                body.as_object_mut().unwrap().remove("parse_mode");
            }
            loop {
                let (status, resp) =
                    crate::services::channel_media_service::platform_json_value_with_timeout(
                        http.post(&url).json(&body),
                        std::time::Duration::from_secs(20),
                    )
                    .await?;
                super::workspace_response(status)?;
                if status.is_server_error() || resp.get("ok").and_then(|v| v.as_bool()).is_none() {
                    return Err(crate::services::channel_media_service::upload_failed());
                }
                if resp["ok"] != true {
                    if super::workspace_post()
                        && status.as_u16() != 429
                        && !matches!(
                            resp["error_code"].as_u64(),
                            Some(400 | 401 | 403 | 404 | 409 | 429)
                        )
                    {
                        return Err(crate::services::channel_text_delivery::unconfirmed());
                    }
                    if !fallback
                        && body.get("entities").is_some()
                        && crate::services::telegram_formatting::parse_refusal(status, &resp)
                    {
                        crate::services::telegram_formatting::record_fallback().await?;
                        body.as_object_mut().unwrap().remove("entities");
                        body.as_object_mut().unwrap().remove("parse_mode");
                        fallback = true;
                        continue;
                    }
                    if let Some(error) = retry_refusal(status, &resp) {
                        return Err(error);
                    }
                    // Never retain provider descriptions, which can contain user text.
                    let description = resp["description"].as_str().unwrap_or_default();
                    if status.is_client_error() {
                        if UNREACHABLE_TARGET_MARKERS
                            .iter()
                            .any(|marker| description.contains(marker))
                        {
                            return Err(
                                crate::services::channel_platform::classify_upstream_refusal(
                                    "Telegram",
                                    description,
                                    UNREACHABLE_TARGET_MARKERS,
                                ),
                            );
                        }
                        return Err(AppError::ChannelPlatformError(
                            crate::services::telegram_formatting::REJECTED.into(),
                        ));
                    }
                    return Err(crate::services::channel_media_service::upload_failed());
                }
                if !status.is_success() {
                    return Err(crate::services::channel_media_service::upload_failed());
                }
                let message_id = resp["result"]["message_id"]
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or_else(crate::services::channel_media_service::upload_failed)?;
                return Ok(Some(message_id.to_string()));
            }
        })
    }
}

impl Default for TelegramAdapter {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Map Telegram `chat.type` string to our normalized conversation type.
fn map_conversation_type(chat_type: &str) -> &'static str {
    match chat_type {
        "private" => "private",
        "group" | "supergroup" => "group",
        "channel" => "channel",
        _ => "private",
    }
}

/// Detect content type from a Telegram message value.
fn detect_content_type(msg: &serde_json::Value) -> &'static str {
    if msg.get("photo").is_some() {
        "image"
    } else if msg.get("document").is_some() {
        "file"
    } else if msg.get("audio").is_some() {
        "audio"
    } else if msg.get("video").is_some()
        || msg.get("video_note").is_some()
        || msg.get("animation").is_some()
    {
        "video"
    } else if msg.get("voice").is_some() {
        "audio"
    } else if msg.get("sticker").is_some() {
        "image"
    } else if msg.get("location").is_some() {
        "unknown"
    } else if msg.get("text").is_some() {
        "text"
    } else {
        "unknown"
    }
}

/// Build attachment list from a Telegram message value.
pub(crate) fn extract_attachments(msg: &serde_json::Value) -> Vec<InboundAttachment> {
    let mut attachments = Vec::new();

    // Photo: array of PhotoSize, pick the last (largest) one
    if let Some(photos) = msg.get("photo").and_then(|v| v.as_array())
        && let Some(largest) = photos.last()
    {
        let file_id = largest
            .get("file_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        attachments.push(InboundAttachment {
            content_type: "image".to_string(),
            url: file_id.to_string(),
            platform_message_id: None,
            file_key: None,
            image_key: None,
            filename: None,
            mime_type: None,
            size_bytes: largest.get("file_size").and_then(|v| v.as_u64()),
        });
    }

    // Document
    if let Some(doc) = msg.get("document") {
        let file_id = doc
            .get("file_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        attachments.push(InboundAttachment {
            content_type: "file".to_string(),
            url: file_id.to_string(),
            platform_message_id: None,
            file_key: None,
            image_key: None,
            filename: doc
                .get("file_name")
                .and_then(|v| v.as_str())
                .map(String::from),
            mime_type: doc
                .get("mime_type")
                .and_then(|v| v.as_str())
                .map(String::from),
            size_bytes: doc.get("file_size").and_then(|v| v.as_u64()),
        });
    }

    // Audio
    if let Some(audio) = msg.get("audio") {
        let file_id = audio
            .get("file_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        attachments.push(InboundAttachment {
            content_type: "audio".to_string(),
            url: file_id.to_string(),
            platform_message_id: None,
            file_key: None,
            image_key: None,
            filename: audio
                .get("file_name")
                .and_then(|v| v.as_str())
                .map(String::from),
            mime_type: audio
                .get("mime_type")
                .and_then(|v| v.as_str())
                .map(String::from),
            size_bytes: audio.get("file_size").and_then(|v| v.as_u64()),
        });
    }

    // Video
    if let Some(video) = msg.get("video") {
        let file_id = video
            .get("file_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        attachments.push(InboundAttachment {
            content_type: "video".to_string(),
            url: file_id.to_string(),
            platform_message_id: None,
            file_key: None,
            image_key: None,
            filename: video
                .get("file_name")
                .and_then(|v| v.as_str())
                .map(String::from),
            mime_type: video
                .get("mime_type")
                .and_then(|v| v.as_str())
                .map(String::from),
            size_bytes: video.get("file_size").and_then(|v| v.as_u64()),
        });
    }

    // Voice
    if let Some(voice) = msg.get("voice") {
        let file_id = voice
            .get("file_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        attachments.push(InboundAttachment {
            content_type: "audio".to_string(),
            url: file_id.to_string(),
            platform_message_id: None,
            file_key: None,
            image_key: None,
            filename: None,
            mime_type: voice
                .get("mime_type")
                .and_then(|v| v.as_str())
                .map(String::from),
            size_bytes: voice.get("file_size").and_then(|v| v.as_u64()),
        });
    }

    for (field, kind) in [
        ("sticker", "image"),
        ("video_note", "video"),
        ("animation", "video"),
    ] {
        if let Some(media) = msg.get(field)
            && let Some(file_id) = media["file_id"].as_str()
        {
            attachments.push(InboundAttachment {
                content_type: kind.into(),
                url: file_id.into(),
                platform_message_id: None,
                file_key: None,
                image_key: None,
                filename: media["file_name"].as_str().map(str::to_string),
                mime_type: media["mime_type"].as_str().map(str::to_string),
                size_bytes: media["file_size"].as_u64(),
            });
        }
    }
    attachments
}

/// Build the sender display name from Telegram `from` object.
fn sender_display_name(from: &serde_json::Value) -> Option<String> {
    let first = from.get("first_name").and_then(|v| v.as_str())?;
    let last = from.get("last_name").and_then(|v| v.as_str());
    match last {
        Some(l) => Some(format!("{first} {l}")),
        None => Some(first.to_string()),
    }
}

/// Extract the message value from a Telegram update. Checks `message`,
/// `edited_message`, and `channel_post` in order.
fn extract_message(update: &serde_json::Value) -> Option<&serde_json::Value> {
    update
        .get("message")
        .or_else(|| update.get("edited_message"))
        .or_else(|| update.get("channel_post"))
}

/// The forum topic a native Telegram message belongs to, as its decimal
/// `message_thread_id`, only when Telegram itself flags the message with
/// `is_topic_message: true` (set on every topic message since Bot API 6.3).
///
/// Telegram also sets `message_thread_id` on replies in non-forum supergroups
/// and inside a forum's General topic, where it is the reply-chain root, so
/// neither the field alone nor `chat.is_forum` is evidence of a topic.
pub(crate) fn topic_of(native: &serde_json::Value) -> Option<String> {
    (native.get("is_topic_message").and_then(|v| v.as_bool()) == Some(true))
        .then(|| {
            native
                .get("message_thread_id")
                .and_then(|v| v.as_i64())
                .filter(|id| *id > 0)
                .map(|id| id.to_string())
        })
        .flatten()
}

/// Resolve only the outbound topic declared by a gateway Activity. Inbound
/// partitioning keeps conversation.thread_id exactly as the gateway sent it.
/// Telegram facts are the gateway's declaration, not NyxID-verified facts.
pub fn gateway_topic_id(platform: &str, activity: &serde_json::Value) -> Option<String> {
    let sent = activity["conversation"]["thread_id"]
        .as_str()
        .map(str::to_owned);
    if !matches!(platform, "telegram" | "telegram-new") {
        return sent;
    }
    let positive = |id: &String| id.parse::<i64>().is_ok_and(|id| id > 0);
    let facts = &activity["thread"];
    if facts["version"] == 1 {
        return (facts["kind"] == "topic")
            .then(|| {
                facts["native_thread_id"]
                    .as_str()
                    .map(str::to_owned)
                    .filter(positive)
            })
            .flatten();
    }
    sent.filter(positive)
}

/// Parse a single Telegram message value into an [`InboundMessage`].
fn parse_message(msg: &serde_json::Value, raw: serde_json::Value) -> Option<InboundMessage> {
    let message_id = msg.get("message_id")?.as_i64()?;
    let chat = msg.get("chat")?;
    let chat_id = chat.get("id")?.as_i64()?;
    let chat_type = chat
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("private");

    let from = msg.get("from");
    let sender_id = from
        .and_then(|f| f.get("id"))
        .and_then(|v| v.as_i64())
        .map(|id| id.to_string())
        .unwrap_or_default();

    let display_name = from.and_then(sender_display_name);

    let content_type = detect_content_type(msg);
    // The relay envelope must match Telegram's raw text for gateway verification.
    // NyxBot enriches it from the authenticated raw content at its own boundary.
    let text = msg
        .get("text")
        .and_then(|v| v.as_str())
        .or_else(|| msg.get("caption").and_then(|v| v.as_str()))
        .map(String::from);

    let reply_to = msg
        .get("reply_to_message")
        .and_then(|r| r.get("message_id"))
        .and_then(|v| v.as_i64())
        .map(|id| id.to_string());

    let thread_id = msg
        .get("message_thread_id")
        .and_then(|v| v.as_i64())
        .map(|id| id.to_string());

    // The gateway verifies this list against the sending message's own media.
    // Quoted files are retained separately in NyxID's inbound metadata.
    let attachments = extract_attachments(msg);

    Some(InboundMessage {
        embedded_attachments: Vec::new(),
        embedded_attachments_omitted: 0,
        platform_message_id: message_id.to_string(),
        conversation_id: chat_id.to_string(),
        conversation_type: map_conversation_type(chat_type).to_string(),
        sender_platform_id: sender_id,
        sender_display_name: display_name,
        content_type: content_type.to_string(),
        text,
        attachments,
        reply_to_platform_message_id: reply_to,
        thread_id,
        raw_data: raw,
    })
}

// ---------------------------------------------------------------------------
// PlatformAdapter implementation
// ---------------------------------------------------------------------------

fn build_message_body(conversation_id: &str, reply: &OutboundReply) -> serde_json::Value {
    let text = reply.text.as_deref().unwrap_or("");

    let mut body = serde_json::json!({
        "chat_id": conversation_id,
        "text": text,
        "parse_mode": "Markdown",
    });

    if let Some(entities) = reply.metadata.as_ref().and_then(|m| m.get("entities")) {
        body.as_object_mut().unwrap().remove("parse_mode");
        body["entities"] = entities.clone();
    }
    if let Some(protected) = reply
        .metadata
        .as_ref()
        .and_then(|m| m.get("protect_content"))
        .and_then(|v| v.as_bool())
    {
        body["protect_content"] = protected.into();
    }

    if let Some(ref reply_to_id) = reply.reply_to_platform_message_id
        && let Ok(id) = reply_to_id.parse::<i64>()
    {
        body["reply_to_message_id"] = serde_json::json!(id);
    }

    if let Some(thread) = crate::services::channel_image_audience::native_thread("telegram", reply)
        && let Ok(id) = thread.parse::<i64>()
    {
        body["message_thread_id"] = serde_json::json!(id);
    }

    body
}

fn build_edit_message_body(
    conversation_id: &str,
    platform_message_id: &str,
    edit: &OutboundEdit,
) -> AppResult<serde_json::Value> {
    let message_id = platform_message_id
        .parse::<i64>()
        .map_err(|_| AppError::ValidationError("Telegram message_id must be an i64".to_string()))?;
    if !crate::services::channel_reply_plan::commonmark(edit.metadata.as_ref())
        && !edit
            .metadata
            .as_ref()
            .is_some_and(|m| m["text_format"] == "telegram_entities")
    {
        // Existing public edits ignore formatting metadata; preserve that wire
        // behavior until the caller opts into the new rendering contract.
        return Ok(
            serde_json::json!({"chat_id":conversation_id,"message_id":message_id,
            "text":edit.text.as_deref().unwrap_or(""),"parse_mode":"Markdown"}),
        );
    }
    let reply = OutboundReply {
        text: edit.text.clone(),
        metadata: edit.metadata.clone(),
        attachments: vec![],
        reply_to_platform_message_id: None,
    };
    let parts = crate::services::channel_reply_plan::text_parts(&reply, "telegram")?;
    if parts.len() != 1 {
        return Err(AppError::ValidationError(
            "A Telegram edit must fit one message".into(),
        ));
    }
    // Edits historically send only chat/message identity, text and formatting.
    // Send-only context must not leak into an edit when CommonMark is selected.
    let mut body = serde_json::json!({"chat_id":conversation_id,"message_id":message_id,
        "text":parts[0].text.as_deref().unwrap_or(""),"parse_mode":"Markdown"});
    if let Some(entities) = parts[0].metadata.as_ref().and_then(|m| m.get("entities")) {
        body.as_object_mut().unwrap().remove("parse_mode");
        body["entities"] = entities.clone();
    }
    Ok(body)
}

fn retry_refusal(status: reqwest::StatusCode, value: &serde_json::Value) -> Option<AppError> {
    (value["ok"] == false && (value["error_code"] == 429 || status.as_u16() == 429)).then(|| {
        AppError::RateLimitedWithRetry {
            retry_after: value["parameters"]["retry_after"]
                .as_u64()
                .unwrap_or(1)
                .clamp(1, 86400),
        }
    })
}

impl TelegramAdapter {
    pub(crate) fn for_api_base(base: &str) -> Self {
        Self {
            base_url: format!("{base}/bot"),
            file_base_url: format!("{base}/file/bot"),
        }
    }
}

#[cfg(test)]
impl TelegramAdapter {
    pub(crate) fn media_test_adapter(base: &str) -> Self {
        Self {
            base_url: format!("{base}/bot"),
            file_base_url: format!("{base}/file/bot"),
        }
    }
}

#[async_trait::async_trait]
impl PlatformAdapter for TelegramAdapter {
    async fn send_typing(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        thread_id: Option<&str>,
    ) -> AppResult<bool> {
        let mut body = serde_json::json!({"chat_id": conversation_id, "action":"typing"});
        if let Some(thread) = thread_id {
            let thread = thread
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| AppError::ValidationError("Invalid Telegram topic".into()))?;
            body["message_thread_id"] = serde_json::json!(thread);
        }
        let response = media::response_json(
            http.post(format!(
                "{}{}/sendChatAction",
                self.base_url, credentials.token
            ))
            .timeout(std::time::Duration::from_secs(3))
            .json(&body),
        )
        .await?;
        Ok(response["ok"] == true && response["result"] == true)
    }

    async fn resolve_thread(
        &self,
        _http: &reqwest::Client,
        _credentials: &crate::services::channel_platform::BotCredentials<'_>,
        facts: &crate::models::channel_thread::ChannelThreadFacts,
        ancestors: &[crate::models::channel_thread::ChannelThreadFacts],
    ) -> AppResult<Option<crate::models::channel_thread::ChannelThreadFacts>> {
        Ok(self.resolve_native_thread(facts, ancestors))
    }

    async fn send_thread_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        target: &crate::services::channel_thread_service::ThreadReplyTarget,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        self.reply_in_thread(http, credentials, target, reply).await
    }

    fn thread_facts(
        &self,
        inbound: &InboundMessage,
        bot: &ChannelBot,
        _bot_user_id: Option<&str>,
    ) -> Option<crate::models::channel_thread::ChannelThreadFacts> {
        super::thread_facts::telegram(inbound, bot)
    }

    fn thread_capabilities(&self) -> crate::services::channel_platform::ThreadCapabilities {
        crate::services::channel_platform::ThreadCapabilities {
            thread_reply: true,
            thread_follow: true,
            ..Default::default()
        }
    }

    fn display_name(&self) -> &str {
        "Telegram bot token"
    }
    fn media_capabilities(&self) -> MediaCapabilities {
        MediaCapabilities::ALL
    }
    /// Thread metadata: message_thread_id.
    fn outbound_capabilities(&self) -> crate::services::channel_platform::OutboundCapabilities {
        crate::services::channel_platform::OutboundCapabilities {
            initiated_send: true,
            reply_to: true,
            thread: true,
            edit: true,
        }
    }

    fn platform_id(&self) -> &str {
        "telegram"
    }

    fn message_ids_are_chat_scoped(&self) -> bool {
        true
    }

    fn registration(&self) -> super::super::channel_platform::RegistrationDescriptor {
        super::super::channel_platform::RegistrationDescriptor {
            documentation_url: Some("https://core.telegram.org/bots/api#setwebhook"),
            fields: &[super::super::channel_registration::RegistrationField {
                hint: Some("Connect an existing Telegram bot using its BotFather token."),
                ..super::super::channel_registration::BOT_TOKEN_FIELD
            }],
            automatic_webhook: true,
            empty_ack_is_text: false,
            webhook_secret_label: None,
            ..Default::default()
        }
    }

    fn reply_context(
        &self,
        thread_id: Option<&str>,
        created_at: chrono::DateTime<chrono::Utc>,
        metadata: &mut Option<serde_json::Value>,
    ) {
        if super::discord::apply_interaction_context(thread_id, created_at, metadata) {
            return;
        }
        if let Some(thread_id) = thread_id {
            super::super::channel_platform::insert_reply_context(
                metadata,
                "message_thread_id",
                thread_id,
            );
        }
    }

    async fn verify_webhook(
        &self,
        bot: &ChannelBot,
        _secrets: Option<&crate::services::channel_platform::PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        _body: &[u8],
    ) -> AppResult<()> {
        let header_value = headers
            .get(SECRET_HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                AppError::ChannelWebhookVerificationFailed(
                    "missing X-Telegram-Bot-Api-Secret-Token header".to_string(),
                )
            })?;

        // Hash the incoming header value and compare with stored hash using
        // constant-time comparison to prevent timing attacks.
        let incoming_hash = hex::encode(Sha256::digest(header_value.as_bytes()));
        let stored_hash = &bot.webhook_secret_hash;

        if incoming_hash
            .as_bytes()
            .ct_eq(stored_hash.as_bytes())
            .into()
        {
            Ok(())
        } else {
            Err(AppError::ChannelWebhookVerificationFailed(
                "secret token mismatch".to_string(),
            ))
        }
    }

    async fn parse_inbound(&self, body: &[u8]) -> AppResult<Vec<InboundMessage>> {
        let update: serde_json::Value = serde_json::from_slice(body)
            .map_err(|e| AppError::BadRequest(format!("invalid Telegram update JSON: {e}")))?;

        let msg = match extract_message(&update) {
            Some(m) => m,
            None => return Ok(Vec::new()),
        };

        match parse_message(msg, update.clone()) {
            Some(inbound) => Ok(vec![inbound]),
            None => Ok(Vec::new()),
        }
    }

    async fn chat_title(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
    ) -> AppResult<Option<String>> {
        let response = media::response_json(
            http.get(format!("{}{}/getChat", self.base_url, credentials.token))
                .query(&[("chat_id", conversation_id)]),
        )
        .await?;
        Ok(response["result"]["title"].as_str().map(str::to_owned))
    }

    async fn fetch_attachment(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        attachment: &InboundAttachment,
        max_bytes: u64,
    ) -> AppResult<FetchedMedia> {
        // Telegram's provider reference is an opaque file_id, never a URL.
        if attachment.url.contains("://") {
            return Err(media::fetch_failed());
        }
        let response = media::response_json(
            http.get(format!("{}{}/getFile", self.base_url, credentials.token))
                .query(&[("file_id", &attachment.url)]),
        )
        .await
        .map_err(|_| media::fetch_failed())?;
        if response["ok"] != true {
            return Err(media::fetch_failed());
        }
        if response["result"]["file_size"]
            .as_u64()
            .is_some_and(|s| s > max_bytes)
        {
            return Err(AppError::ChannelMediaTooLarge);
        }
        let path = response["result"]["file_path"]
            .as_str()
            .ok_or_else(media::fetch_failed)?;
        if path.starts_with('/') || path.contains("..") || path.contains(['?', '#', '\\']) {
            return Err(media::fetch_failed());
        }
        let target = format!("{}{}/{}", self.file_base_url, credentials.token, path);
        media::download(
            &target,
            &["api.telegram.org"],
            Some(&self.file_base_url),
            None,
            attachment,
            max_bytes,
        )
        .await
    }

    async fn send_reply_outcome(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<crate::services::channel_platform::SendOutcome> {
        use crate::services::channel_platform::SendOutcome;
        if reply.attachments.is_empty() {
            return self
                .send_reply(http, credentials, conversation_id, reply)
                .await
                .map(SendOutcome::legacy);
        }
        if reply.text.as_deref().is_some_and(|text| !text.is_empty()) {
            let mut text = reply.clone();
            text.attachments.clear();
            self.send_reply(http, credentials, conversation_id, &text)
                .await?;
        }
        let (sent, error) = self
            .send_attachments(http, credentials, conversation_id, reply)
            .await;
        if sent.is_empty()
            && let Some(error) = error
        {
            return Err(error);
        }
        Ok(SendOutcome {
            final_id: sent.last().map(|(_, id)| id.clone()),
            delivered_kinds: Some(sent.iter().map(|(kind, _)| *kind).collect()),
            observation: None,
            error,
        })
    }

    async fn send_bound_reply_outcome(
        &self,
        _db: &mongodb::Database,
        http: &reqwest::Client,
        bot: &ChannelBot,
        original: &crate::models::channel_message::ChannelMessage,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
        thread_target: Option<&crate::services::channel_thread_service::ThreadReplyTarget>,
    ) -> AppResult<crate::services::channel_platform::SendOutcome> {
        if let Some(target) = thread_target {
            if self.platform_id() != bot.platform || !target.matches(bot, original, conversation_id)
            {
                return Err(crate::services::channel_thread_service::unavailable());
            }
            return self
                .thread_reply_outcome(http, credentials, target, reply)
                .await;
        }
        self.send_reply_outcome(http, credentials, conversation_id, reply)
            .await
    }

    async fn send_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        if crate::services::channel_reply_plan::commonmark(reply.metadata.as_ref()) {
            let parts = crate::services::channel_reply_plan::text_parts(reply, "telegram")?;
            if parts.len() != 1 {
                return Err(AppError::ValidationError(
                    "Telegram multipart text must use the shared delivery planner".into(),
                ));
            }
            return self
                .send_reply(http, credentials, conversation_id, &parts[0])
                .await;
        }
        if !reply.attachments.is_empty() {
            if reply.text.as_deref().is_some_and(|s| !s.is_empty()) {
                let mut text = reply.clone();
                text.attachments.clear();
                self.send_reply(http, credentials, conversation_id, &text)
                    .await?;
            }
            let (sent, error) = self
                .send_attachments(http, credentials, conversation_id, reply)
                .await;
            if let Some(error) = error {
                return Err(error);
            }
            return Ok(sent.last().map(|(_, id)| id.clone()));
        }
        self.send_text_body(
            http,
            credentials.token,
            build_message_body(conversation_id, reply),
        )
        .await
    }

    async fn edit_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        platform_message_id: &str,
        edit: &OutboundEdit,
    ) -> AppResult<()> {
        let mut body = build_edit_message_body(conversation_id, platform_message_id, edit)?;
        let mut method = "editMessageText";
        let mut fallback = false;
        loop {
            let url = format!("{}{}/{method}", self.base_url, credentials.token);
            let (status, resp) =
                crate::services::channel_media_service::platform_json_value_with_timeout(
                    http.post(&url).json(&body),
                    std::time::Duration::from_secs(20),
                )
                .await?;
            if status.is_server_error() || resp.get("ok").and_then(|v| v.as_bool()).is_none() {
                return Err(crate::services::channel_media_service::upload_failed());
            }
            if status.is_success() && resp["ok"] == true {
                return Ok(());
            }
            let description = resp["description"].as_str().unwrap_or_default();
            if !fallback
                && (body.get("entities").is_some() || body.get("caption_entities").is_some())
                && crate::services::telegram_formatting::parse_refusal(status, &resp)
            {
                crate::services::telegram_formatting::record_fallback().await?;
                for key in ["entities", "caption_entities", "parse_mode"] {
                    body.as_object_mut().unwrap().remove(key);
                }
                fallback = true;
                continue;
            }
            if method == "editMessageText"
                && status == reqwest::StatusCode::BAD_REQUEST
                && description == "Bad Request: there is no text in the message to edit"
            {
                method = "editMessageCaption";
                let mut caption = serde_json::json!({
                    "chat_id":body["chat_id"],"message_id":body["message_id"],"caption":body["text"]
                });
                if let Some(parse_mode) = body.get("parse_mode") {
                    caption["parse_mode"] = parse_mode.clone();
                }
                if let Some(entities) = body.get("entities") {
                    caption["caption_entities"] = entities.clone();
                }
                body = caption;
                continue;
            }
            if description.starts_with("Bad Request: message is not modified") {
                return Ok(());
            }
            if let Some(error) = retry_refusal(status, &resp) {
                return Err(error);
            }
            if status.is_client_error() {
                if UNREACHABLE_TARGET_MARKERS
                    .iter()
                    .any(|marker| description.contains(marker))
                {
                    return Err(
                        crate::services::channel_platform::classify_upstream_refusal(
                            "Telegram",
                            description,
                            UNREACHABLE_TARGET_MARKERS,
                        ),
                    );
                }
                return Err(AppError::ChannelPlatformError(
                    crate::services::telegram_formatting::REJECTED.into(),
                ));
            }
            return Err(crate::services::channel_media_service::upload_failed());
        }
    }

    async fn register_webhook(
        &self,
        http: &reqwest::Client,
        bot_token: &str,
        webhook_url: &str,
        secret: &str,
    ) -> AppResult<()> {
        let body = serde_json::json!({
            "url": webhook_url,
            "secret_token": secret,
            "allowed_updates": ["message", "edited_message", "channel_post"],
        });

        let url = format!("{}{bot_token}/setWebhook", self.base_url);
        let resp: serde_json::Value = http
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "Telegram setWebhook request failed: {}",
                    e.without_url()
                ))
            })?
            .json()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "Telegram setWebhook response parse failed: {}",
                    e.without_url()
                ))
            })?;

        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let description = resp
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(AppError::ChannelPlatformError(format!(
                "Telegram setWebhook failed: {description}"
            )));
        }

        Ok(())
    }

    async fn verify_bot_token(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
    ) -> AppResult<BotIdentity> {
        let bot_token = credentials.token;
        if bot_token.is_empty()
            || !bot_token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
        {
            return Err(AppError::ValidationError(
                "Invalid Telegram bot token".into(),
            ));
        }
        let url = format!("{}{bot_token}/getMe", self.base_url);
        let response = http.get(&url).send().await.map_err(|e| {
            AppError::ChannelPlatformError(format!(
                "Telegram getMe request failed: {}",
                e.without_url()
            ))
        })?;
        super::check_token_verification_status(
            &response,
            "Telegram getMe",
            "Telegram rejected the bot token. Copy the token from BotFather and try again.",
        )?;
        let resp: serde_json::Value = response.json().await.map_err(|e| {
            AppError::ChannelPlatformError(format!(
                "Telegram getMe response parse failed: {}",
                e.without_url()
            ))
        })?;

        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let description = resp
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("invalid bot token");
            return Err(AppError::ChannelPlatformError(format!(
                "Telegram getMe failed: {description}"
            )));
        }

        let result = resp.get("result").ok_or_else(|| {
            AppError::ChannelPlatformError("Telegram getMe response missing result".to_string())
        })?;

        let bot_id = result.get("id").and_then(|v| v.as_i64()).ok_or_else(|| {
            AppError::ChannelPlatformError("Telegram getMe response missing bot id".to_string())
        })?;
        if bot_id <= 0
            || result
                .get("is_bot")
                .is_some_and(|value| value.as_bool() != Some(true))
        {
            return Err(AppError::ChannelPlatformError(
                "Telegram did not verify a bot identity".into(),
            ));
        }

        let username = result
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let display_name = result
            .get("first_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);

        Ok(BotIdentity {
            platform_bot_id: bot_id.to_string(),
            platform_bot_username: username.to_string(),
            display_name,
        })
    }

    fn handle_challenge(&self, _body: &[u8]) -> Option<serde_json::Value> {
        // Telegram does not use a webhook challenge mechanism.
        None
    }
}

impl TelegramAdapter {
    pub(super) async fn thread_reply_outcome(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        target: &crate::services::channel_thread_service::ThreadReplyTarget,
        reply: &OutboundReply,
    ) -> AppResult<crate::services::channel_platform::SendOutcome> {
        if reply.attachments.is_empty() {
            return self
                .reply_in_thread(http, credentials, target, reply)
                .await
                .map(crate::services::channel_platform::SendOutcome::legacy);
        }
        let facts = self
            .resolve_native_thread(target.facts(), &[])
            .ok_or_else(crate::services::channel_thread_service::unavailable)?;
        let mut reply = reply.clone();
        reply.metadata = Some(serde_json::json!({"message_thread_id": facts.native_thread_id}));
        reply.reply_to_platform_message_id = Some(facts.message_id);
        self.send_reply_outcome(http, credentials, &facts.chat_id, &reply)
            .await
    }

    async fn send_attachments(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation: &str,
        reply: &OutboundReply,
    ) -> (Vec<(MediaKind, String)>, Option<AppError>) {
        let context = build_message_body(conversation, reply);
        let mut sent = Vec::new();
        for attachment in &reply.attachments {
            let result: AppResult<(MediaKind, String)> = async {
                let (method, field) = match attachment.kind {
                    MediaKind::Image => ("sendPhoto", "photo"),
                    MediaKind::File => ("sendDocument", "document"),
                    MediaKind::Audio => ("sendAudio", "audio"),
                    MediaKind::Video => ("sendVideo", "video"),
                };
                let form = |field| -> AppResult<reqwest::multipart::Form> {
                    let mut form = reqwest::multipart::Form::new()
                        .text("chat_id", conversation.to_owned())
                        .part(field, media::multipart_part(attachment)?);
                    if let Some(caption) = &attachment.caption {
                        form = form.text("caption", caption.clone());
                    }
                    for key in [
                        "reply_to_message_id",
                        "message_thread_id",
                        "protect_content",
                    ] {
                        if let Some(value) = context.get(key) {
                            form = form.text(key, value.to_string());
                        }
                    }
                    Ok(form)
                };
                let (status, response) = media::platform_json_value(
                    http.post(format!("{}{}/{method}", self.base_url, credentials.token))
                        .multipart(form(field)?),
                )
                .await?;
                if let Some(error) = retry_refusal(status, &response) {
                    return Err(error);
                }
                let fallback = attachment.kind == MediaKind::Image
                    && (status.is_success() || status == reqwest::StatusCode::BAD_REQUEST)
                    && response["ok"] == false
                    && response["error_code"].as_i64() == Some(400)
                    && photo_document_fallback(
                        response["description"].as_str().unwrap_or_default(),
                    );
                let (kind, response) = if fallback {
                    let (status, response) = media::platform_json_value(
                        http.post(format!(
                            "{}{}/sendDocument",
                            self.base_url, credentials.token
                        ))
                        .multipart(form("document")?),
                    )
                    .await?;
                    if let Some(error) = retry_refusal(status, &response) {
                        return Err(error);
                    }
                    (
                        MediaKind::File,
                        media::platform_response(
                            status,
                            response,
                            "Telegram",
                            UNREACHABLE_TARGET_MARKERS,
                        )?,
                    )
                } else {
                    (
                        attachment.kind,
                        media::platform_response(
                            status,
                            response,
                            "Telegram",
                            UNREACHABLE_TARGET_MARKERS,
                        )?,
                    )
                };
                match response["ok"].as_bool() {
                    Some(false) => {
                        return Err(
                            crate::services::channel_platform::classify_upstream_refusal(
                                "Telegram",
                                response["description"]
                                    .as_str()
                                    .unwrap_or("provider refusal"),
                                UNREACHABLE_TARGET_MARKERS,
                            ),
                        );
                    }
                    Some(true) => {}
                    None => return Err(media::upload_failed()),
                }
                let id = response["result"]["message_id"]
                    .as_i64()
                    .ok_or_else(media::upload_failed)?;
                Ok((kind, id.to_string()))
            }
            .await;
            match result {
                Ok(receipt) => sent.push(receipt),
                Err(error) => return (sent, Some(error)),
            }
        }
        (sent, None)
    }
}

fn photo_document_fallback(description: &str) -> bool {
    let text = description.to_ascii_lowercase();
    if [
        "chat not found",
        "message thread not found",
        "replied message not found",
        "bot was blocked",
        "topic_closed",
        "not enough rights",
        "have no rights to send photos",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    {
        return false;
    }
    [
        "photo_invalid_dimensions",
        "photo_save_file_invalid",
        "photo_ext_invalid",
        "photo_crop_size_small",
        "image_process_failed",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn token_verification_classifies_http_rejections_before_json() {
        let server = wiremock::MockServer::start().await;
        let adapter = TelegramAdapter::for_api_base(&server.uri());
        super::super::assert_token_verification_statuses(
            &adapter,
            &server,
            "private-token",
            "Telegram getMe",
        )
        .await;
    }

    // -- parse_inbound -------------------------------------------------------

    #[tokio::test]
    async fn parse_text_message() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 100,
            "message": {
                "message_id": 42,
                "from": {
                    "id": 111222333,
                    "is_bot": false,
                    "first_name": "Alice",
                    "last_name": "Smith",
                    "username": "alice"
                },
                "chat": {
                    "id": 111222333,
                    "type": "private"
                },
                "date": 1700000000,
                "text": "Hello bot"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.platform_message_id, "42");
        assert_eq!(m.conversation_id, "111222333");
        assert_eq!(m.conversation_type, "private");
        assert_eq!(m.sender_platform_id, "111222333");
        assert_eq!(m.sender_display_name.as_deref(), Some("Alice Smith"));
        assert_eq!(m.content_type, "text");
        assert_eq!(m.text.as_deref(), Some("Hello bot"));
        assert!(m.attachments.is_empty());
        assert!(m.reply_to_platform_message_id.is_none());
    }

    #[tokio::test]
    async fn parse_photo_message() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 101,
            "message": {
                "message_id": 43,
                "from": {
                    "id": 111222333,
                    "is_bot": false,
                    "first_name": "Bob"
                },
                "chat": {
                    "id": -100123456,
                    "type": "supergroup"
                },
                "date": 1700000001,
                "photo": [
                    { "file_id": "small_photo", "file_unique_id": "a", "width": 90, "height": 90, "file_size": 1000 },
                    { "file_id": "large_photo", "file_unique_id": "b", "width": 800, "height": 600, "file_size": 50000 }
                ],
                "caption": "Check this out"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.conversation_type, "group");
        assert_eq!(m.content_type, "image");
        assert_eq!(m.text.as_deref(), Some("Check this out"));
        assert_eq!(m.attachments.len(), 1);
        // Should pick the largest photo
        assert_eq!(m.attachments[0].url, "large_photo");
        assert_eq!(m.attachments[0].size_bytes, Some(50000));
    }

    #[tokio::test]
    async fn parse_document_message() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 102,
            "message": {
                "message_id": 44,
                "from": { "id": 999, "is_bot": false, "first_name": "Test" },
                "chat": { "id": 999, "type": "private" },
                "date": 1700000002,
                "document": {
                    "file_id": "doc_file_id",
                    "file_unique_id": "doc_unique",
                    "file_name": "report.pdf",
                    "mime_type": "application/pdf",
                    "file_size": 123456
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.content_type, "file");
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].filename.as_deref(), Some("report.pdf"));
        assert_eq!(
            m.attachments[0].mime_type.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(m.attachments[0].size_bytes, Some(123456));
    }

    #[tokio::test]
    async fn parse_empty_update_returns_empty() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 200,
            "callback_query": {
                "id": "abc",
                "from": { "id": 1, "first_name": "X" },
                "data": "some_data"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_edited_message() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 300,
            "edited_message": {
                "message_id": 55,
                "from": { "id": 777, "is_bot": false, "first_name": "Eve" },
                "chat": { "id": 777, "type": "private" },
                "date": 1700000010,
                "edit_date": 1700000020,
                "text": "Edited text"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text.as_deref(), Some("Edited text"));
        assert_eq!(msgs[0].platform_message_id, "55");
    }

    #[tokio::test]
    async fn parse_channel_post() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 400,
            "channel_post": {
                "message_id": 66,
                "chat": { "id": -1001234567890_i64, "type": "channel" },
                "date": 1700000030,
                "text": "Channel announcement"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].conversation_type, "channel");
        assert_eq!(msgs[0].text.as_deref(), Some("Channel announcement"));
        // channel_post often has no `from` field
        assert_eq!(msgs[0].sender_platform_id, "");
    }

    #[tokio::test]
    async fn parse_reply_to_message() {
        let adapter = TelegramAdapter::new();
        let body = serde_json::json!({
            "update_id": 500,
            "message": {
                "message_id": 77,
                "from": { "id": 888, "is_bot": false, "first_name": "Reply" },
                "chat": { "id": 888, "type": "private" },
                "date": 1700000040,
                "text": "This is a reply",
                "reply_to_message": {
                    "message_id": 50,
                    "from": { "id": 999, "is_bot": true, "first_name": "Bot" },
                    "chat": { "id": 888, "type": "private" },
                    "date": 1700000030,
                    "text": "Original message"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].reply_to_platform_message_id.as_deref(), Some("50"));
    }

    // -- conversation_type mapping -------------------------------------------

    #[test]
    fn conversation_type_mapping() {
        assert_eq!(map_conversation_type("private"), "private");
        assert_eq!(map_conversation_type("group"), "group");
        assert_eq!(map_conversation_type("supergroup"), "group");
        assert_eq!(map_conversation_type("channel"), "channel");
        assert_eq!(map_conversation_type("unknown_type"), "private");
    }

    // -- content_type detection ----------------------------------------------

    #[test]
    fn content_type_detection() {
        let text_msg = serde_json::json!({ "text": "hello" });
        assert_eq!(detect_content_type(&text_msg), "text");

        let photo_msg = serde_json::json!({ "photo": [] });
        assert_eq!(detect_content_type(&photo_msg), "image");

        let doc_msg = serde_json::json!({ "document": {} });
        assert_eq!(detect_content_type(&doc_msg), "file");

        let audio_msg = serde_json::json!({ "audio": {} });
        assert_eq!(detect_content_type(&audio_msg), "audio");

        let video_msg = serde_json::json!({ "video": {} });
        assert_eq!(detect_content_type(&video_msg), "video");

        let voice_msg = serde_json::json!({ "voice": {} });
        assert_eq!(detect_content_type(&voice_msg), "audio");

        let sticker_msg = serde_json::json!({ "sticker": {} });
        assert_eq!(detect_content_type(&sticker_msg), "image");

        let location_msg = serde_json::json!({ "location": {} });
        assert_eq!(detect_content_type(&location_msg), "unknown");

        let empty_msg = serde_json::json!({});
        assert_eq!(detect_content_type(&empty_msg), "unknown");
    }

    // -- handle_challenge ----------------------------------------------------

    #[test]
    fn handle_challenge_returns_none() {
        let adapter = TelegramAdapter::new();
        assert!(adapter.handle_challenge(b"{}").is_none());
        assert!(adapter.handle_challenge(b"").is_none());
    }

    #[test]
    fn edit_message_body_uses_numeric_id_and_markdown() {
        let edit = OutboundEdit {
            text: Some("*updated*".into()),
            metadata: Some(serde_json::json!({"message_thread_id": 99, "reply_markup": {}})),
        };
        assert_eq!(
            build_edit_message_body("-100123", "42", &edit).unwrap(),
            serde_json::json!({
                "chat_id": "-100123", "message_id": 42, "text": "*updated*", "parse_mode": "Markdown"
            })
        );
        for id in ["invalid", "9223372036854775808"] {
            assert!(matches!(
                build_edit_message_body("chat", id, &edit),
                Err(AppError::ValidationError(_))
            ));
        }
    }

    #[tokio::test]
    async fn native_edit_success_noop_and_classified_refusals() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };
        let mut responses = vec![
            (
                200,
                serde_json::json!({"ok": true, "result": {"message_id": 42}}),
                None,
            ),
            (
                400,
                serde_json::json!({"ok": false, "description": "Bad Request: message is not modified: specified new message content and reply markup are exactly the same"}),
                None,
            ),
        ];
        for marker in UNREACHABLE_TARGET_MARKERS {
            responses.push((400, serde_json::json!({"ok": false, "description": format!("Bad Request: {marker}: private content")}), Some(*marker)));
        }
        for (status, response, refusal) in responses {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/bottest-token/editMessageText"))
                .and(body_json(serde_json::json!({"chat_id": "-100123", "message_id": 42, "text": "updated", "parse_mode": "Markdown"})))
                .respond_with(ResponseTemplate::new(status).set_body_json(response))
                .expect(1).mount(&server).await;
            let adapter = TelegramAdapter {
                base_url: format!("{}/bot", server.uri()),
                file_base_url: format!("{}/file/bot", server.uri()),
            };
            let result = adapter
                .edit_reply(
                    &reqwest::Client::new(),
                    &"test-token".into(),
                    "-100123",
                    "42",
                    &OutboundEdit {
                        text: Some("updated".into()),
                        metadata: None,
                    },
                )
                .await;
            if let Some(marker) = refusal {
                assert!(
                    matches!(result, Err(AppError::ChannelConversationNotReachable(reason)) if reason == format!("Telegram: {marker}"))
                );
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn native_edit_media_caption_fallback_preserves_noop_and_refusal_classification() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };
        for (status, response, refused) in [
            (200, serde_json::json!({"ok": true}), false),
            (
                400,
                serde_json::json!({"ok": false, "description": "Bad Request: message is not modified"}),
                false,
            ),
            (
                400,
                serde_json::json!({"ok": false, "description": "Bad Request: message can't be edited"}),
                true,
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/bottest-token/editMessageText"))
                .and(body_json(serde_json::json!({"chat_id": "-100123", "message_id": 42, "text": "*updated*", "parse_mode": "Markdown"})))
                .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "ok": false, "description": "Bad Request: there is no text in the message to edit"
                })))
                .expect(1).mount(&server).await;
            Mock::given(method("POST"))
                .and(path("/bottest-token/editMessageCaption"))
                .and(body_json(serde_json::json!({"chat_id": "-100123", "message_id": 42, "caption": "*updated*", "parse_mode": "Markdown"})))
                .respond_with(ResponseTemplate::new(status).set_body_json(response))
                .expect(1).mount(&server).await;
            let adapter = TelegramAdapter {
                base_url: format!("{}/bot", server.uri()),
                file_base_url: format!("{}/file/bot", server.uri()),
            };
            let result = adapter
                .edit_reply(
                    &reqwest::Client::new(),
                    &"test-token".into(),
                    "-100123",
                    "42",
                    &OutboundEdit {
                        text: Some("*updated*".into()),
                        metadata: None,
                    },
                )
                .await;
            if refused {
                assert!(matches!(
                    result,
                    Err(AppError::ChannelConversationNotReachable(_))
                ));
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn verify_bot_token_reports_display_name() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        for (first_name, expected) in [
            (serde_json::json!(" Acme Support "), Some("Acme Support")),
            (serde_json::json!("  "), None),
            (serde_json::Value::Null, None),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/bottest-token/getMe"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "ok": true,
                    "result": {"id": 42, "is_bot": true, "first_name": first_name, "username": "acme_bot"}
                })))
                .expect(1)
                .mount(&server)
                .await;
            let adapter = TelegramAdapter {
                base_url: format!("{}/bot", server.uri()),
                file_base_url: format!("{}/file/bot", server.uri()),
            };
            let identity = adapter
                .verify_bot_token(
                    &reqwest::Client::new(),
                    &crate::services::channel_platform::BotCredentials {
                        billing: None,
                        token: "test-token",
                        platform_bot_id: None,
                        platform_secrets: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(identity.platform_bot_id, "42");
            assert_eq!(identity.platform_bot_username, "acme_bot");
            assert_eq!(identity.display_name.as_deref(), expected);
        }
    }

    // -- platform_id ---------------------------------------------------------

    #[test]
    fn platform_id_is_telegram() {
        let adapter = TelegramAdapter::new();
        assert_eq!(adapter.platform_id(), "telegram");
    }

    // -- verify_webhook ------------------------------------------------------

    #[tokio::test]
    async fn verify_webhook_valid_secret() {
        let adapter = TelegramAdapter::new();
        let secret = "my_webhook_secret_123";
        let stored_hash = hex::encode(Sha256::digest(secret.as_bytes()));

        let bot = make_test_bot(&stored_hash);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(SECRET_HEADER, secret.parse().unwrap());

        let result = adapter.verify_webhook(&bot, None, &headers, b"").await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn verify_webhook_invalid_secret() {
        let adapter = TelegramAdapter::new();
        let stored_hash = hex::encode(Sha256::digest(b"correct_secret"));

        let bot = make_test_bot(&stored_hash);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(SECRET_HEADER, "wrong_secret".parse().unwrap());

        let result = adapter.verify_webhook(&bot, None, &headers, b"").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn verify_webhook_missing_header() {
        let adapter = TelegramAdapter::new();
        let bot = make_test_bot("somehash");
        let headers = axum::http::HeaderMap::new();

        let result = adapter.verify_webhook(&bot, None, &headers, b"").await;
        assert!(result.is_err());
    }

    // -- test helper ---------------------------------------------------------

    fn make_test_bot(webhook_secret_hash: &str) -> ChannelBot {
        ChannelBot {
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            platform: "telegram".to_string(),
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
            bot_token_encrypted: vec![0; 16],
            platform_bot_id: "123456789".to_string(),
            platform_bot_username: "testbot".to_string(),
            webhook_registered: true,
            webhook_secret_hash: webhook_secret_hash.to_string(),
            app_id: None,
            app_secret_encrypted: None,
            lark_verification_token_encrypted: None,
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "active".to_string(),
            is_active: true,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    // -- parse_inbound invalid JSON ------------------------------------------

    #[tokio::test]
    async fn parse_inbound_invalid_json() {
        let adapter = TelegramAdapter::new();
        let result = adapter.parse_inbound(b"not json").await;
        assert!(result.is_err());
    }

    // -- sender_display_name -------------------------------------------------

    #[test]
    fn display_name_first_only() {
        let from = serde_json::json!({ "first_name": "Alice" });
        assert_eq!(sender_display_name(&from), Some("Alice".to_string()));
    }

    #[test]
    fn display_name_first_and_last() {
        let from = serde_json::json!({ "first_name": "Alice", "last_name": "Smith" });
        assert_eq!(sender_display_name(&from), Some("Alice Smith".to_string()));
    }

    #[test]
    fn display_name_missing() {
        let from = serde_json::json!({ "id": 123 });
        assert_eq!(sender_display_name(&from), None);
    }

    // -- extract_attachments -------------------------------------------------

    #[test]
    fn extract_voice_attachment() {
        let msg = serde_json::json!({
            "voice": {
                "file_id": "voice_file",
                "file_unique_id": "v1",
                "duration": 5,
                "mime_type": "audio/ogg",
                "file_size": 9876
            }
        });
        let attachments = extract_attachments(&msg);
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].content_type, "audio");
        assert_eq!(attachments[0].url, "voice_file");
        assert_eq!(attachments[0].mime_type.as_deref(), Some("audio/ogg"));
        assert_eq!(attachments[0].size_bytes, Some(9876));
        assert!(attachments[0].filename.is_none());
    }

    #[test]
    fn relay_text_keeps_the_provider_contract_while_raw_content_retains_forward_context() {
        let update = serde_json::json!({"message":{
            "message_id":7,"chat":{"id":123,"type":"private"},
            "from":{"id":123,"is_bot":false},"text":"Read the menu",
            "entities":[{"type":"text_link","offset":9,"length":4,"url":"https://example.test/menu"}],
            "forward_origin":{"type":"hidden_user","sender_user_name":"Restaurant"},
            "quote":{"text":"Dinner at eight"}
        }});
        let message = parse_message(&update["message"], update.clone()).unwrap();
        assert_eq!(message.text.as_deref(), update["message"]["text"].as_str());
        let content = crate::services::telegram_input::content(&message.raw_data["message"]);
        for expected in [
            "Read the menu",
            "https://example.test/menu",
            "Restaurant",
            "Dinner at eight",
        ] {
            assert!(content.contains(expected));
        }
    }

    #[test]
    fn quoted_handles_preserve_every_own_attachment_download_index() {
        let update = serde_json::json!({"message":{
            "message_id":7,"chat":{"id":123,"type":"private"},
            "from":{"id":123,"is_bot":false},
            "photo":[{"file_id":"own-photo"}],
            "document":{"file_id":"own-animation"},
            "animation":{"file_id":"own-animation"},
            "external_reply":{"document":{"file_id":"own-animation"},
                "video_note":{"file_id":"quoted-video"}}
        }});
        let inbound = parse_message(&update["message"], update.clone()).unwrap();
        let stored = crate::services::channel_relay_service::inbound_metadata(
            "bot",
            "conversation",
            "owner",
            "telegram",
            &inbound,
            "route",
            "event",
        );
        assert_eq!(
            inbound
                .attachments
                .iter()
                .map(|a| a.url.as_str())
                .collect::<Vec<_>>(),
            ["own-photo", "own-animation", "own-animation"]
        );
        assert_eq!(
            stored
                .attachments
                .iter()
                .map(|a| a.provider_ref.as_str())
                .collect::<Vec<_>>(),
            [
                "own-photo",
                "own-animation",
                "own-animation",
                "quoted-video"
            ]
        );
        for (index, attachment) in inbound.attachments.iter().enumerate() {
            assert_eq!(stored.attachments[index].provider_ref, attachment.url);
        }
        let turn_files = crate::services::telegram_input::stored_attachments(&stored.attachments);
        assert_eq!(
            turn_files
                .iter()
                .map(|a| a.url.as_str())
                .collect::<Vec<_>>(),
            ["own-photo", "own-animation", "quoted-video"]
        );
        assert_eq!(stored.original_message, Some(false));
    }

    #[test]
    fn extract_no_attachments() {
        let msg = serde_json::json!({ "text": "just text" });
        let attachments = extract_attachments(&msg);
        assert!(attachments.is_empty());
    }

    // -- thread_id -----------------------------------------------------------

    async fn parse_one(
        adapter: &TelegramAdapter,
        key: &str,
        message: serde_json::Value,
    ) -> InboundMessage {
        let mut update = serde_json::json!({ "update_id": 600 });
        update[key] = message;
        let raw = serde_json::to_vec(&update).unwrap();
        let mut msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert_eq!(msgs.len(), 1);
        msgs.remove(0)
    }

    fn supergroup_reply(message_id: i64, root: i64, topic: bool, forum: bool) -> serde_json::Value {
        let mut chat = serde_json::json!({ "id": -100999, "type": "supergroup" });
        if forum {
            chat["is_forum"] = serde_json::json!(true);
        }
        let mut message = serde_json::json!({
            "message_id": message_id,
            "message_thread_id": root,
            "from": { "id": 111, "is_bot": false, "first_name": "Thread" },
            "chat": chat,
            "date": 1700000050,
            "text": "Reply",
            "reply_to_message": {
                "message_id": root,
                "from": { "id": 222, "is_bot": false, "first_name": "Root" },
                "chat": { "id": -100999, "type": "supergroup" },
                "date": 1700000040,
                "text": "Root message"
            }
        });
        if topic {
            message["is_topic_message"] = serde_json::json!(true);
        }
        message
    }

    #[tokio::test]
    async fn parse_thread_id_preserves_existing_reply_chain_partitions() {
        let adapter = TelegramAdapter::new();
        // A forum topic message: `is_topic_message` marks it, with or without
        // a reply inside the topic, on messages and edits alike.
        let topic = parse_one(&adapter, "message", supergroup_reply(88, 42, true, true)).await;
        assert_eq!(topic.thread_id.as_deref(), Some("42"));
        assert_eq!(topic.reply_to_platform_message_id.as_deref(), Some("42"));
        let mut plain_topic = supergroup_reply(89, 42, true, true);
        plain_topic
            .as_object_mut()
            .unwrap()
            .remove("reply_to_message");
        assert_eq!(
            parse_one(&adapter, "message", plain_topic)
                .await
                .thread_id
                .as_deref(),
            Some("42")
        );
        assert_eq!(
            parse_one(
                &adapter,
                "edited_message",
                supergroup_reply(90, 42, true, true)
            )
            .await
            .thread_id
            .as_deref(),
            Some("42")
        );
        // A reply in a plain supergroup carries the reply-chain root as
        // `message_thread_id`: its inbound thread key stays intact while its
        // outbound audience is chat-level.
        let chain = parse_one(&adapter, "message", supergroup_reply(91, 16, false, false)).await;
        assert_eq!(chain.thread_id.as_deref(), Some("16"));
        assert_eq!(chain.reply_to_platform_message_id.as_deref(), Some("16"));
        // Nor is a reply chain in a forum's General topic: the forum flag on
        // the chat alone proves nothing about this message.
        assert_eq!(
            parse_one(&adapter, "message", supergroup_reply(92, 16, false, true))
                .await
                .thread_id
                .as_deref(),
            Some("16")
        );
        // The literal flag must be true; any other value is no evidence.
        let mut falsy = supergroup_reply(93, 42, false, true);
        falsy["is_topic_message"] = serde_json::json!(false);
        assert_eq!(
            parse_one(&adapter, "message", falsy)
                .await
                .thread_id
                .as_deref(),
            Some("42")
        );
        let mut string_flag = supergroup_reply(94, 42, false, true);
        string_flag["is_topic_message"] = serde_json::json!("true");
        assert_eq!(
            parse_one(&adapter, "message", string_flag)
                .await
                .thread_id
                .as_deref(),
            Some("42")
        );
    }

    /// Replies and tool images use outbound topic evidence independently: a reply-chain
    /// answer stays in the chat (no `message_thread_id`, one image audience
    /// with the chat), a topic answer carries the topic and is its own
    /// audience (#1884 P15).
    #[tokio::test]
    async fn reply_chain_answers_stay_in_the_chat_and_share_its_image_audience() {
        use crate::services::channel_image_audience::resolve;
        let adapter = TelegramAdapter::new();
        let chain = parse_one(&adapter, "message", supergroup_reply(17, 16, false, false)).await;
        let topic = parse_one(&adapter, "message", supergroup_reply(18, 7, true, true)).await;
        let answer = |inbound: &InboundMessage| {
            let mut reply = OutboundReply {
                text: Some("hi".into()),
                metadata: None,
                attachments: vec![],
                reply_to_platform_message_id: Some(inbound.platform_message_id.clone()),
            };
            adapter.reply_context(
                topic_of(&inbound.raw_data["message"]).as_deref(),
                chrono::Utc::now(),
                &mut reply.metadata,
            );
            reply
        };
        let chain_reply = answer(&chain);
        let body = build_message_body("-100999", &chain_reply);
        assert_eq!(body["reply_to_message_id"], 17);
        assert!(body.get("message_thread_id").is_none(), "{body}");
        let topic_reply = answer(&topic);
        let body = build_message_body("-100999", &topic_reply);
        assert_eq!(body["reply_to_message_id"], 18);
        assert_eq!(body["message_thread_id"], 7);
        let chat_level = OutboundReply {
            text: None,
            metadata: None,
            attachments: vec![],
            reply_to_platform_message_id: None,
        };
        assert_eq!(
            resolve("bot", "telegram", "-100999", &chain_reply),
            resolve("bot", "telegram", "-100999", &chat_level)
        );
        assert_eq!(
            resolve("bot", "telegram", "-100999", &chain_reply),
            "bot\u{1f}-100999\u{1f}"
        );
        assert_eq!(
            resolve("bot", "telegram", "-100999", &topic_reply),
            "bot\u{1f}-100999\u{1f}7"
        );
        assert_ne!(
            resolve("bot", "telegram", "-100999", &topic_reply),
            resolve("bot", "telegram", "-100999", &chat_level)
        );
    }
    #[test]
    fn initiated_request_and_declared_reply_thread_capabilities() {
        let mut reply = OutboundReply {
            attachments: vec![],
            text: Some("hello".into()),
            reply_to_platform_message_id: None,
            metadata: None,
        };
        assert_eq!(
            build_message_body("123", &reply),
            serde_json::json!({ "chat_id": "123", "text": "hello", "parse_mode": "Markdown" })
        );
        reply.reply_to_platform_message_id = Some("42".into());
        reply.metadata = Some(serde_json::json!({ "message_thread_id": "7" }));
        let body = build_message_body("123", &reply);
        assert_eq!(body["reply_to_message_id"], 42);
        assert_eq!(body["message_thread_id"], 7);
    }

    #[test]
    fn upstream_target_refusals_are_classified_and_other_diagnostics_are_bounded() {
        for marker in UNREACHABLE_TARGET_MARKERS {
            let description = format!("{marker}: private message content");
            let error = crate::services::channel_platform::classify_upstream_refusal(
                "telegram",
                &description,
                UNREACHABLE_TARGET_MARKERS,
            );
            assert!(matches!(
                error,
                AppError::ChannelConversationNotReachable(_)
            ));
            assert!(!error.to_string().contains("private message content"));
        }
        for description in [
            "can't parse entities: reserved character".to_string(),
            "界".repeat(201),
        ] {
            let error = crate::services::channel_platform::classify_upstream_refusal(
                "telegram",
                &description,
                UNREACHABLE_TARGET_MARKERS,
            );
            let expected: String = description.chars().take(200).collect();
            assert!(matches!(error, AppError::ChannelPlatformError(detail)
                if detail == format!("telegram send failed: {expected}")));
        }
    }

    #[test]
    fn photo_document_fallback_accepts_only_photo_processing_markers() {
        for marker in [
            "PHOTO_INVALID_DIMENSIONS",
            "PHOTO_SAVE_FILE_INVALID",
            "PHOTO_EXT_INVALID",
            "PHOTO_CROP_SIZE_SMALL",
            "IMAGE_PROCESS_FAILED",
        ] {
            assert!(photo_document_fallback(marker), "{marker}");
        }
    }

    #[test]
    fn photo_document_fallback_rejects_non_photo_refusals() {
        for marker in [
            "wrong file identifier",
            "wrong type of the web page content",
            "failed to get HTTP URL content",
            "file must be non-empty",
            "wrong padding in the data",
            "chat not found",
            "message thread not found",
            "replied message not found",
            "bot was blocked by the user",
            "TOPIC_CLOSED",
            "not enough rights",
            "have no rights to send photos",
            "can't parse entities",
            "PHOTO_INVALID_DIMENSIONS; chat not found",
        ] {
            assert!(!photo_document_fallback(marker), "{marker}");
        }
    }

    /// Gateway Activities carry no native payload: version 1 thread facts
    /// decide, otherwise the gateway's id is kept only as a positive integer
    /// and never rewritten. Other platforms pass through exactly as sent.
    #[test]
    fn gateway_telegram_thread_ids_follow_version_1_thread_facts_and_stay_decimal() {
        let activity = |thread_id: serde_json::Value, facts: serde_json::Value| {
            serde_json::json!({
                "conversation": {
                    "id": "-100999",
                    "kind": "group",
                    "thread_id": thread_id,
                },
                "thread": facts,
            })
        };
        let topic = serde_json::json!({ "version": 1, "kind": "topic", "chat_id": "-100999", "message_id": "18", "native_thread_id": "7", "root_id": "7" });
        let chain = serde_json::json!({ "version": 1, "kind": "reply_chain", "chat_id": "-100999", "message_id": "17", "parent_message_id": "16" });
        for platform in ["telegram", "telegram-new"] {
            assert_eq!(
                gateway_topic_id(platform, &activity(serde_json::json!("7"), topic.clone()))
                    .as_deref(),
                Some("7")
            );
            // A reply chain is chat-level even though the gateway sent an id.
            assert_eq!(
                gateway_topic_id(platform, &activity(serde_json::json!("16"), chain.clone())),
                None
            );
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(
                        serde_json::json!("16"),
                        serde_json::json!({ "version": 1, "kind": "native" })
                    )
                ),
                None
            );
            // A topic fact without a usable native id is not a topic either.
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(
                        serde_json::json!("7"),
                        serde_json::json!({ "version": 1, "kind": "topic", "native_thread_id": "topic-7" })
                    )
                ),
                None
            );
            // Other versions or absent facts: positive integers survive as sent.
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(serde_json::json!("16"), serde_json::Value::Null)
                )
                .as_deref(),
                Some("16")
            );
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(
                        serde_json::json!("0007"),
                        serde_json::json!({ "version": 2, "kind": "reply_chain" })
                    )
                )
                .as_deref(),
                Some("0007")
            );
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(serde_json::json!("0"), serde_json::Value::Null)
                ),
                None
            );
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(serde_json::json!("omt_thread"), serde_json::Value::Null)
                ),
                None
            );
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(serde_json::json!(""), serde_json::Value::Null)
                ),
                None
            );
            assert_eq!(
                gateway_topic_id(
                    platform,
                    &activity(serde_json::Value::Null, serde_json::Value::Null)
                ),
                None
            );
        }
        assert_eq!(
            gateway_topic_id("lark", &activity(serde_json::json!("omt_thread"), chain)).as_deref(),
            Some("omt_thread")
        );
        assert_eq!(
            gateway_topic_id(
                "slack",
                &activity(
                    serde_json::json!("1700000000.000100"),
                    serde_json::Value::Null
                )
            )
            .as_deref(),
            Some("1700000000.000100")
        );
        assert_eq!(
            gateway_topic_id(
                "lark",
                &activity(serde_json::json!(""), serde_json::Value::Null)
            )
            .as_deref(),
            Some("")
        );
    }
}

#[cfg(test)]
mod typing_tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };
    #[tokio::test]
    async fn typing_uses_exact_chat_topic_and_never_sends_a_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bottest/sendChatAction"))
            .and(body_json(
                serde_json::json!({"chat_id":"-100","message_thread_id":42,"action":"typing"}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok":true,"result":true})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let adapter = TelegramAdapter {
            base_url: format!("{}/bot", server.uri()),
            file_base_url: String::new(),
        };
        let credentials = crate::services::channel_platform::BotCredentials {
            token: "test",
            platform_bot_id: None,
            platform_secrets: None,
            billing: None,
        };
        assert!(
            adapter
                .send_typing(&reqwest::Client::new(), &credentials, "-100", Some("42"))
                .await
                .unwrap()
        );
        assert!(
            adapter
                .send_typing(&reqwest::Client::new(), &credentials, "-100", Some("bad"))
                .await
                .is_err()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[cfg(test)]
#[path = "telegram_formatting_tests.rs"]
mod formatting_tests;

#[cfg(test)]
#[path = "telegram_wire_compatibility_tests.rs"]
mod wire_compatibility_tests;

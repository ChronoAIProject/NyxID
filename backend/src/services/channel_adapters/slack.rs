//! Slack platform adapter for the Channel Bot Relay system.
//!
//! Implements [`PlatformAdapter`] over the Slack Events API (HTTP mode):
//!
//! * Webhook verification uses HMAC-SHA256 over `v0:{timestamp}:{body}` keyed
//!   on the app's signing secret, with a 5-minute replay window.
//! * `parse_inbound` normalizes `event_callback` envelopes into our
//!   platform-agnostic [`InboundMessage`] shape, focusing on `message` and
//!   `app_mention` events. Bot-authored messages are skipped to break reply
//!   loops.
//! * `send_reply` posts via `chat.postMessage` with the bot's `xoxb-` token,
//!   honoring `thread_ts` for threaded replies and returning the message `ts`.
//! * `register_webhook` is a no-op; Slack apps configure the Request URL in
//!   the App Manifest / Event Subscriptions UI (parity with Discord and
//!   Lark/Feishu).
//! * `verify_bot_token` calls `auth.test` to retrieve the bot user id and
//!   handle.
//! * `handle_challenge` answers Slack's one-time `url_verification` request.
//!
//! Field mapping for [`crate::models::channel_bot::ChannelBot`]:
//!
//! | ChannelBot field            | Slack value                           |
//! | --------------------------- | ------------------------------------- |
//! | `bot_token_encrypted`       | `xoxb-...` bot user token             |
//! | `app_secret_encrypted`      | App **signing secret** (for HMAC)     |
//! | `webhook_secret_hash`       | (unused; populated with raw signing   |
//! |                             | secret at verify time by the webhook  |
//! |                             | handler, mirroring the Lark pattern)  |
//! | `platform_bot_id`           | Bot user id from `auth.test`          |
//! | `platform_bot_username`     | Bot handle from `auth.test`           |

const UNREACHABLE_TARGET_MARKERS: &[&str] = &[
    "channel_not_found",
    "not_in_channel",
    "is_archived",
    "message_not_found",
    "cant_update_message",
    "edit_window_closed",
];

#[path = "slack_thread.rs"]
mod thread;

use crate::services::channel_media_service as media;
use crate::services::channel_platform::{FetchedMedia, MediaCapabilities};

use crate::crypto::hmac_keys::HmacKeyInit;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::errors::{AppError, AppResult};
use crate::models::channel_bot::ChannelBot;
use crate::services::channel_platform::{
    BotIdentity, InboundAttachment, InboundMessage, OutboundEdit, OutboundReply, PlatformAdapter,
    PlatformVerifySecrets,
};

type HmacSha256 = Hmac<Sha256>;

const SLACK_API_BASE: &str = "https://slack.com/api";
const FORMATTING_FALLBACK: &str = "slack_formatting_fallback";
const SIGNATURE_HEADER: &str = "x-slack-signature";
const TIMESTAMP_HEADER: &str = "x-slack-request-timestamp";
/// Replay window per Slack's recommendation
/// (https://api.slack.com/authentication/verifying-requests-from-slack).
const MAX_TIMESTAMP_SKEW_SECS: i64 = 60 * 5;

/// Slack platform adapter.
///
/// Stateless — all per-bot state (signing secret, bot token, team id) lives
/// on the [`ChannelBot`] document.
pub struct SlackAdapter {
    base_url: String,
}

impl SlackAdapter {
    pub fn new() -> Self {
        Self {
            base_url: SLACK_API_BASE.to_string(),
        }
    }
}

impl Default for SlackAdapter {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Map a Slack channel id prefix to our normalized conversation type.
///
/// Slack channel ids are prefix-tagged: `C` = public channel, `G` = private
/// group / mpim, `D` = direct message. Anything else is treated as a group
/// to stay consistent with Lark/Feishu fallback behavior.
fn map_conversation_type(channel_id: &str) -> &'static str {
    match channel_id.chars().next() {
        Some('D') => "private",
        Some('C') => "channel",
        Some('G') => "group",
        _ => "group",
    }
}

/// Detect a content type from a Slack `message` event value.
fn detect_content_type(event: &serde_json::Value) -> &'static str {
    if let Some(files) = event.get("files").and_then(|v| v.as_array())
        && let Some(first) = files.first()
    {
        let mimetype = first.get("mimetype").and_then(|v| v.as_str()).unwrap_or("");
        if mimetype.starts_with("image/") {
            return "image";
        }
        if mimetype.starts_with("audio/") {
            return "audio";
        }
        if mimetype.starts_with("video/") {
            return "video";
        }
        return "file";
    }
    if event.get("text").and_then(|v| v.as_str()).is_some() {
        return "text";
    }
    "unknown"
}

/// Extract the `files` array on a Slack message event into our generic
/// [`InboundAttachment`] shape. The `url_private` field requires the bot
/// token to download (parity with Telegram which returns `file_id`s, not
/// pre-signed URLs).
fn extract_attachments(event: &serde_json::Value) -> Vec<InboundAttachment> {
    let Some(files) = event.get("files").and_then(|v| v.as_array()) else {
        return Vec::new();
    };

    files
        .iter()
        .map(|file| {
            let mimetype = file.get("mimetype").and_then(|v| v.as_str()).unwrap_or("");
            let category = if mimetype.starts_with("image/") {
                "image"
            } else if mimetype.starts_with("audio/") {
                "audio"
            } else if mimetype.starts_with("video/") {
                "video"
            } else {
                "file"
            };

            InboundAttachment {
                content_type: category.to_string(),
                url: file
                    .get("url_private")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                platform_message_id: None,
                file_key: None,
                image_key: None,
                filename: file.get("name").and_then(|v| v.as_str()).map(String::from),
                mime_type: if mimetype.is_empty() {
                    None
                } else {
                    Some(mimetype.to_string())
                },
                size_bytes: file.get("size").and_then(|v| v.as_u64()),
            }
        })
        .collect()
}

/// Parse Slack's `Retry-After` response header. Slack always sends this as
/// whole seconds (never an HTTP-date), but we defensively bound the result
/// to a sensible range to avoid surprising downstream consumers.
fn parse_retry_after(header: Option<&axum::http::HeaderValue>) -> Option<u64> {
    header
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        // Cap at 1 hour — anything larger is almost certainly misconfigured.
        .map(|s| s.min(3600))
}

/// Build a rate-limit error for `chat.postMessage`. Kept as a helper so both
/// the HTTP-429 path and the `ok:false` JSON path produce consistent messages
/// and so the shape is easy to update later if we add a structured variant.
fn slack_rate_limited(source: &str, retry_after_secs: Option<u64>) -> AppError {
    match retry_after_secs {
        Some(secs) => AppError::ChannelPlatformError(format!(
            "Slack chat.postMessage rate limited ({source}); retry after {secs}s"
        )),
        None => AppError::ChannelPlatformError(format!(
            "Slack chat.postMessage rate limited ({source}); retry later"
        )),
    }
}

/// True if this `message`/`app_mention` event was produced by a bot, in which
/// case we must skip it to avoid reply loops. Slack flags bot-authored
/// messages with `bot_id` and/or `subtype: "bot_message"`.
fn is_bot_event(event: &serde_json::Value) -> bool {
    if event.get("bot_id").is_some() {
        return true;
    }
    matches!(
        event.get("subtype").and_then(|v| v.as_str()),
        Some("bot_message")
    )
}

/// Parse a Slack `event_callback` inner event into an [`InboundMessage`].
fn parse_event(event: &serde_json::Value, raw: serde_json::Value) -> Option<InboundMessage> {
    let event_type = event.get("type").and_then(|v| v.as_str())?;

    // Only chat-bound event types we care about. Other types (`reaction_added`,
    // `channel_created`, etc.) are ignored at this layer.
    if !matches!(event_type, "message" | "app_mention") {
        return None;
    }

    if is_bot_event(event) {
        return None;
    }

    // Skip non-routable message subtypes (edits, deletes, joins, leaves).
    // We deliberately allow `file_share` and the (default) absence of
    // `subtype`, which are real user messages.
    if let Some(subtype) = event.get("subtype").and_then(|v| v.as_str())
        && !matches!(subtype, "file_share" | "thread_broadcast")
    {
        return None;
    }

    let channel = event.get("channel").and_then(|v| v.as_str())?;
    let ts = event.get("ts").and_then(|v| v.as_str())?;

    let user = event
        .get("user")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let text = event.get("text").and_then(|v| v.as_str()).map(String::from);

    let thread_ts = event
        .get("thread_ts")
        .and_then(|v| v.as_str())
        .map(String::from);

    // Slack threads everything off the parent's `ts`. If `thread_ts` exists
    // and differs from `ts`, this message is a reply within the thread.
    let reply_to = thread_ts
        .as_ref()
        .and_then(|t| if t == ts { None } else { Some(t.clone()) });

    let attachments = extract_attachments(event);

    Some(InboundMessage {
        embedded_attachments: Vec::new(),
        embedded_attachments_omitted: 0,
        platform_message_id: ts.to_string(),
        conversation_id: channel.to_string(),
        conversation_type: map_conversation_type(channel).to_string(),
        sender_platform_id: user,
        sender_display_name: None,
        content_type: detect_content_type(event).to_string(),
        text,
        attachments,
        reply_to_platform_message_id: reply_to,
        thread_id: thread_ts,
        raw_data: raw,
    })
}

// ---------------------------------------------------------------------------
// PlatformAdapter implementation
// ---------------------------------------------------------------------------

fn build_post_message_body(reply: &OutboundReply, conversation_id: &str) -> serde_json::Value {
    let text = reply.text.as_deref().unwrap_or("");

    let mut body = serde_json::json!({
        "channel": conversation_id,
        "text": text,
    });

    if let Some(markdown) = reply
        .metadata
        .as_ref()
        .and_then(|m| m.get("mrkdwn"))
        .and_then(|m| m.as_bool())
    {
        body["mrkdwn"] = markdown.into();
    }
    let thread_ts = crate::services::channel_image_audience::native_thread("slack", reply);
    if let Some(ts) = thread_ts {
        body["thread_ts"] = serde_json::json!(ts);
    }

    // Optional Block Kit passthrough — agents that want richer payloads
    // can set `metadata.blocks`. The array is forwarded as-is; Slack
    // validates server-side.
    if let Some(metadata) = reply.metadata.as_ref()
        && let Some(blocks) = metadata.get("blocks")
    {
        body["blocks"] = blocks.clone();
    }

    body
}

tokio::task_local! {
    static PLANNED_TEXT_PART: std::cell::Cell<bool>;
}

/// Only the saved and proactive text journals can install fallback authority.
/// API-supplied metadata is never sufficient to authorize a second send.
pub(crate) async fn with_planned_text_part<F: std::future::Future>(
    planned: bool,
    send: F,
) -> F::Output {
    if planned {
        PLANNED_TEXT_PART
            .scope(std::cell::Cell::new(true), send)
            .await
    } else {
        send.await
    }
}

fn build_update_message_body(
    conversation_id: &str,
    platform_message_id: &str,
    edit: &OutboundEdit,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "channel": conversation_id,
        "ts": platform_message_id,
        "text": edit.text.as_deref().unwrap_or(""),
    });
    if let Some(blocks) = edit
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("blocks"))
    {
        body["blocks"] = blocks.clone();
    }
    body
}

#[cfg(test)]
impl SlackAdapter {
    pub(crate) fn media_test_adapter(base: &str) -> Self {
        Self {
            base_url: base.into(),
        }
    }
}

#[async_trait::async_trait]
impl PlatformAdapter for SlackAdapter {
    async fn resolve_thread(
        &self,
        _http: &reqwest::Client,
        _credentials: &crate::services::channel_platform::BotCredentials<'_>,
        facts: &crate::models::channel_thread::ChannelThreadFacts,
        _ancestors: &[crate::models::channel_thread::ChannelThreadFacts],
    ) -> AppResult<Option<crate::models::channel_thread::ChannelThreadFacts>> {
        Ok(self.resolve_native_thread(facts))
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

    async fn thread_history(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        target: &crate::services::channel_thread_service::ThreadReplyTarget,
        before: chrono::DateTime<chrono::Utc>,
    ) -> AppResult<crate::services::channel_thread_service::ThreadHistory> {
        self.history_in_thread(http, credentials, target, before)
            .await
    }

    fn thread_facts(
        &self,
        inbound: &InboundMessage,
        bot: &ChannelBot,
        bot_user_id: Option<&str>,
    ) -> Option<crate::models::channel_thread::ChannelThreadFacts> {
        super::thread_facts::slack(inbound, bot, bot_user_id)
    }

    fn thread_capabilities(&self) -> crate::services::channel_platform::ThreadCapabilities {
        crate::services::channel_platform::ThreadCapabilities {
            thread_reply: true,
            thread_follow: true,
            thread_history: true,
            ..Default::default()
        }
    }

    fn display_name(&self) -> &str {
        "Slack"
    }
    fn media_capabilities(&self) -> MediaCapabilities {
        MediaCapabilities::ALL
    }
    /// Thread metadata: thread_ts.
    fn outbound_capabilities(&self) -> crate::services::channel_platform::OutboundCapabilities {
        crate::services::channel_platform::OutboundCapabilities {
            initiated_send: true,
            reply_to: true,
            thread: true,
            edit: true,
        }
    }

    fn platform_id(&self) -> &str {
        "slack"
    }

    fn registration(&self) -> super::super::channel_platform::RegistrationDescriptor {
        use super::super::channel_registration::{
            BOT_TOKEN_FIELD, RegistrationDescriptor, RegistrationField,
        };
        RegistrationDescriptor {
            documentation_url: Some("https://api.slack.com/apis/events-api"),
            required_suffix: " for Slack",
            setup_instructions: &[
                "In Slack app settings > Event Subscriptions, enable Events and set Request URL to the Callback URL shown here. Slack verifies the URL automatically.",
                "Subscribe to the bot message events for the conversations you want to receive, grant the matching OAuth scopes and permission to send replies, then save and reinstall the app if Slack requests it.",
                "Invite the bot to the channels it should handle. Assign an agent in NyxID and send a test message.",
            ],
            unsupported_patch_message: Some(
                "verification_token, encrypt_key, and app_id are only supported for Lark/Feishu bots",
            ),
            fields: &[
                BOT_TOKEN_FIELD,
                RegistrationField {
                    name: "app_secret",
                    label: "Signing Secret",
                    storage: "app_secret_encrypted",
                    secret: true,
                    required: true,
                    patchable: true,
                    clearable: false,
                    webhook_secret: true,
                    hint: Some("Basic Information > App Credentials in Slack app settings."),
                    platform_fallback: None,
                },
            ],
            ..RegistrationDescriptor::default()
        }
    }

    fn webhook_policy(&self, body: &[u8]) -> super::super::channel_platform::WebhookPolicy {
        use super::super::channel_platform::WebhookPolicy;
        match self.handle_challenge(body) {
            Some(challenge) => WebhookPolicy::Challenge(challenge),
            None => WebhookPolicy::Inline,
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
            super::super::channel_platform::insert_reply_context(metadata, "thread_ts", thread_id);
        }
    }

    async fn verify_webhook(
        &self,
        _bot: &ChannelBot,
        secrets: Option<&PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> AppResult<()> {
        let signature = headers
            .get(SIGNATURE_HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                AppError::ChannelWebhookVerificationFailed(
                    "missing X-Slack-Signature header".to_string(),
                )
            })?;

        let timestamp_str = headers
            .get(TIMESTAMP_HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                AppError::ChannelWebhookVerificationFailed(
                    "missing X-Slack-Request-Timestamp header".to_string(),
                )
            })?;

        let timestamp: i64 = timestamp_str.parse().map_err(|_| {
            AppError::ChannelWebhookVerificationFailed(
                "invalid X-Slack-Request-Timestamp header".to_string(),
            )
        })?;

        // Replay protection: reject anything older than the configured skew.
        let now = chrono::Utc::now().timestamp();
        if (now - timestamp).abs() > MAX_TIMESTAMP_SKEW_SECS {
            return Err(AppError::ChannelWebhookVerificationFailed(
                "Slack request timestamp outside replay window".to_string(),
            ));
        }

        let signing_secret = secrets
            .and_then(|s| s.get("app_secret"))
            .unwrap_or_default();
        if signing_secret.is_empty() {
            return Err(AppError::ChannelWebhookVerificationFailed(
                "Slack signing secret not configured".to_string(),
            ));
        }

        let body_str = std::str::from_utf8(body).map_err(|_| {
            AppError::ChannelWebhookVerificationFailed(
                "Slack webhook body is not valid UTF-8".to_string(),
            )
        })?;
        let base_string = format!("v0:{timestamp}:{body_str}");

        let mut mac = HmacSha256::new_from_slice(signing_secret.as_bytes()).map_err(|_| {
            AppError::ChannelWebhookVerificationFailed(
                "failed to initialize Slack HMAC verifier".to_string(),
            )
        })?;
        mac.update(base_string.as_bytes());
        let expected = format!("v0={}", hex::encode(mac.finalize().into_bytes()));

        if expected.as_bytes().ct_eq(signature.as_bytes()).into() {
            Ok(())
        } else {
            Err(AppError::ChannelWebhookVerificationFailed(
                "Slack signature verification failed".to_string(),
            ))
        }
    }

    async fn parse_inbound(&self, body: &[u8]) -> AppResult<Vec<InboundMessage>> {
        let payload: serde_json::Value = serde_json::from_slice(body)
            .map_err(|e| AppError::BadRequest(format!("invalid Slack webhook JSON: {e}")))?;

        // url_verification is handled by `handle_challenge` upstream; defensive
        // skip here if it ever lands.
        if payload.get("type").and_then(|v| v.as_str()) == Some("url_verification") {
            return Ok(Vec::new());
        }

        if payload.get("type").and_then(|v| v.as_str()) != Some("event_callback") {
            return Ok(Vec::new());
        }

        let Some(event) = payload.get("event") else {
            return Ok(Vec::new());
        };

        match parse_event(event, payload.clone()) {
            Some(msg) => Ok(vec![msg]),
            None => Ok(Vec::new()),
        }
    }

    async fn fetch_attachment(
        &self,
        _http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        attachment: &InboundAttachment,
        max_bytes: u64,
    ) -> AppResult<FetchedMedia> {
        media::download(
            &attachment.url,
            &["files.slack.com", "*.slack.com"],
            Some(&self.base_url),
            Some(credentials.token),
            attachment,
            max_bytes,
        )
        .await
    }

    async fn send_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        let planned = PLANNED_TEXT_PART
            .try_with(|part| part.replace(false))
            .unwrap_or(false);
        if !reply.attachments.is_empty() {
            if reply.text.as_deref().is_some_and(|s| !s.is_empty()) {
                let mut text = reply.clone();
                text.attachments.clear();
                self.send_reply(http, credentials, conversation_id, &text)
                    .await?;
            }
            let mut last = None;
            let context = build_post_message_body(reply, conversation_id);
            for attachment in &reply.attachments {
                let upload = media::platform_json(
                    http.post(format!("{}/files.getUploadURLExternal", self.base_url))
                        .bearer_auth(credentials.token)
                        .form(&[
                            (
                                "filename",
                                media::safe_filename(attachment.filename.as_deref()),
                            ),
                            ("length", attachment.bytes.len().to_string()),
                        ]),
                    "Slack",
                    UNREACHABLE_TARGET_MARKERS,
                )
                .await?;
                match upload["ok"].as_bool() {
                    Some(true) => {}
                    Some(false) => {
                        return Err(
                            crate::services::channel_platform::classify_upstream_refusal(
                                "Slack",
                                upload["error"].as_str().unwrap_or("provider refusal"),
                                UNREACHABLE_TARGET_MARKERS,
                            ),
                        );
                    }
                    None => return Err(media::upload_failed()),
                }
                let url = upload["upload_url"]
                    .as_str()
                    .ok_or_else(media::upload_failed)?;
                let id = upload["file_id"]
                    .as_str()
                    .ok_or_else(media::upload_failed)?;
                let client = media::media_client(
                    url,
                    Some(&["files.slack.com", "*.slack.com"]),
                    Some(&self.base_url),
                )
                .await?;
                crate::services::channel_platform::mark_provider_attempt().await?;
                let response = client
                    .put(url)
                    .body(attachment.bytes.clone())
                    .send()
                    .await
                    .map_err(|_| media::upload_failed())?;
                if !response.status().is_success() {
                    return Err(
                        crate::services::channel_platform::classify_upstream_refusal(
                            "Slack",
                            &format!("HTTP {}: upload refused", response.status()),
                            &[],
                        ),
                    );
                }
                let mut body =
                    serde_json::json!({"files": [{"id": id}], "channel_id": conversation_id});
                if let Some(caption) = &attachment.caption {
                    body["initial_comment"] = serde_json::json!(caption);
                }
                if let Some(thread) = context.get("thread_ts") {
                    body["thread_ts"] = thread.clone();
                }
                let completed = media::platform_json(
                    http.post(format!("{}/files.completeUploadExternal", self.base_url))
                        .bearer_auth(credentials.token)
                        .json(&body),
                    "Slack",
                    UNREACHABLE_TARGET_MARKERS,
                )
                .await?;
                match completed["ok"].as_bool() {
                    Some(true) => {}
                    Some(false) => {
                        return Err(
                            crate::services::channel_platform::classify_upstream_refusal(
                                "Slack",
                                completed["error"].as_str().unwrap_or("provider refusal"),
                                UNREACHABLE_TARGET_MARKERS,
                            ),
                        );
                    }
                    None => return Err(media::upload_failed()),
                }
                // Completion returns file IDs, not chat message timestamps. Resolve
                // the share receipt so subsequent /reply/update uses a real ts.
                let info = media::platform_json(
                    http.get(format!("{}/files.info", self.base_url))
                        .bearer_auth(credentials.token)
                        .query(&[("file", id)]),
                    "Slack",
                    UNREACHABLE_TARGET_MARKERS,
                )
                .await?;
                match info["ok"].as_bool() {
                    Some(true) => {}
                    Some(false) => {
                        return Err(
                            crate::services::channel_platform::classify_upstream_refusal(
                                "Slack",
                                info["error"].as_str().unwrap_or("provider refusal"),
                                UNREACHABLE_TARGET_MARKERS,
                            ),
                        );
                    }
                    None => return Err(media::upload_failed()),
                }
                last = ["public", "private"].iter().find_map(|scope| {
                    info["file"]["shares"][scope][conversation_id]
                        .as_array()?
                        .last()?["ts"]
                        .as_str()
                        .map(str::to_string)
                });
            }
            return Ok(last);
        }
        let bot_token = credentials.token;
        let mut body = build_post_message_body(reply, conversation_id);
        let can_fall_back = planned && body["mrkdwn"] == false && body.get("blocks").is_some();
        if can_fall_back && crate::services::telegram_formatting::already_fell_back() {
            body.as_object_mut().unwrap().remove("blocks");
        }

        loop {
            let url = format!("{}/chat.postMessage", self.base_url);
            crate::services::channel_platform::mark_provider_attempt().await?;
            let response = http
                .post(&url)
                .header("Authorization", format!("Bearer {bot_token}"))
                .json(&body)
                .send()
                .await
                .map_err(|e| {
                    AppError::ChannelPlatformError(format!(
                        "Slack chat.postMessage request failed: {}",
                        e.without_url()
                    ))
                })?;

            let delay = super::retry_after(&response);
            // Rate-limit signal #1: HTTP 429 with a Retry-After header.
            // https://api.slack.com/docs/rate-limits
            if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                if super::workspace_post() {
                    return Err(AppError::RateLimitedWithRetry { retry_after: delay });
                }
                let retry_after = parse_retry_after(response.headers().get("retry-after"));
                return Err(slack_rate_limited("HTTP 429", retry_after));
            }

            let status = response.status();
            super::workspace_response(status)?;
            let resp: serde_json::Value = response.json().await.map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "Slack chat.postMessage response parse failed: {}",
                    e.without_url()
                ))
            })?;

            if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                let error = resp
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown error");

                if can_fall_back
                    && status == reqwest::StatusCode::OK
                    && resp["ok"] == false
                    && matches!(
                        error,
                        "invalid_blocks" | "invalid_blocks_format" | "msg_blocks_too_long"
                    )
                    && body.as_object_mut().unwrap().remove("blocks").is_some()
                {
                    crate::services::telegram_formatting::record_fallback_notice(
                        FORMATTING_FALLBACK,
                    )
                    .await?;
                    tracing::warn!(code = FORMATTING_FALLBACK, "Slack rejected rich text");
                    continue;
                }

                // Rate-limit signal #2: Slack can also return `{"ok":false,
                // "error":"ratelimited"}` with HTTP 200 on some endpoints.
                // `response_metadata.messages` may carry a human-readable hint.
                if error == "ratelimited" || error == "rate_limited" {
                    if super::workspace_post()
                        && status == reqwest::StatusCode::OK
                        && resp["ok"] == false
                    {
                        return Err(AppError::RateLimitedWithRetry { retry_after: delay });
                    }
                    return Err(slack_rate_limited(error, None));
                }

                if super::workspace_post()
                    && (resp["ok"] != false || !UNREACHABLE_TARGET_MARKERS.contains(&error))
                {
                    return Err(crate::services::channel_text_delivery::unconfirmed());
                }
                return Err(
                    crate::services::channel_platform::classify_upstream_refusal(
                        "Slack",
                        error,
                        UNREACHABLE_TARGET_MARKERS,
                    ),
                );
            }

            let message_id = resp.get("ts").and_then(|v| v.as_str()).map(String::from);
            return Ok(message_id);
        }
    }

    async fn edit_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        platform_message_id: &str,
        edit: &OutboundEdit,
    ) -> AppResult<()> {
        let body = build_update_message_body(conversation_id, platform_message_id, edit);
        let response = http
            .post(format!("{}/chat.update", self.base_url))
            .header("Authorization", format!("Bearer {}", credentials.token))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "Slack chat.update request failed: {}",
                    e.without_url()
                ))
            })?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after = parse_retry_after(response.headers().get("retry-after"));
            return Err(slack_rate_limited("HTTP 429", retry_after));
        }
        let resp: serde_json::Value = response.json().await.map_err(|e| {
            AppError::ChannelPlatformError(format!(
                "Slack chat.update response parse failed: {}",
                e.without_url()
            ))
        })?;
        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let error = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            if error == "ratelimited" || error == "rate_limited" {
                return Err(slack_rate_limited(error, None));
            }
            return Err(
                crate::services::channel_platform::classify_upstream_refusal(
                    "Slack",
                    error,
                    UNREACHABLE_TARGET_MARKERS,
                ),
            );
        }
        Ok(())
    }

    async fn register_webhook(
        &self,
        _http: &reqwest::Client,
        _bot_token: &str,
        _webhook_url: &str,
        _secret: &str,
    ) -> AppResult<()> {
        // Slack Event Subscriptions URLs are configured via the App Manifest
        // / Slack App settings UI, not via API. The Channel Bot service marks
        // the bot `pending_webhook` and the first verified inbound webhook
        // promotes it to `active` — same flow as Discord and Lark/Feishu.
        Ok(())
    }

    async fn verify_bot_token(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
    ) -> AppResult<BotIdentity> {
        let bot_token = credentials.token;
        let url = format!("{}/auth.test", self.base_url);
        let response = http
            .post(&url)
            .header("Authorization", format!("Bearer {bot_token}"))
            .send()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!("Slack auth.test request failed: {e}"))
            })?;
        super::check_token_verification_status(
            &response,
            "Slack auth.test",
            "Slack rejected the bot token. Copy the Bot User OAuth Token from your Slack app's OAuth & Permissions page and try again.",
        )?;
        let resp: serde_json::Value = response.json().await.map_err(|e| {
            AppError::ChannelPlatformError(format!("Slack auth.test response parse failed: {e}"))
        })?;

        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let error = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("invalid_auth");
            return Err(AppError::ChannelPlatformError(format!(
                "Slack auth.test failed: {error}"
            )));
        }

        // Prefer `bot_id` (Bxxxxx) for chat bots; fall back to `user_id`
        // when called against a user token.
        let bot_id = resp
            .get("bot_id")
            .and_then(|v| v.as_str())
            .or_else(|| resp.get("user_id").and_then(|v| v.as_str()))
            .ok_or_else(|| {
                AppError::ChannelPlatformError(
                    "Slack auth.test response missing bot_id/user_id".to_string(),
                )
            })?;

        let username = resp
            .get("user")
            .and_then(|v| v.as_str())
            .unwrap_or("slack_bot");

        Ok(BotIdentity {
            platform_bot_id: bot_id.to_string(),
            display_name: None,
            platform_bot_username: username.to_string(),
        })
    }

    fn handle_challenge(&self, body: &[u8]) -> Option<serde_json::Value> {
        let payload: serde_json::Value = serde_json::from_slice(body).ok()?;
        if payload.get("type").and_then(|v| v.as_str()) != Some("url_verification") {
            return None;
        }
        let challenge = payload.get("challenge")?.as_str()?;
        Some(serde_json::json!({ "challenge": challenge }))
    }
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
        let adapter = SlackAdapter {
            base_url: server.uri(),
        };
        super::super::assert_token_verification_statuses(
            &adapter,
            &server,
            "private-token",
            "Slack auth.test",
        )
        .await;
        server.reset().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"ok":true,"bot_id":"B123","user_id":"U123","user":"TestBot"}),
            ))
            .mount(&server)
            .await;
        let identity = adapter
            .verify_bot_token(
                &reqwest::Client::new(),
                &crate::services::channel_platform::BotCredentials::from("private-token"),
            )
            .await
            .unwrap();
        assert_eq!(identity.platform_bot_id, "B123");
        assert_eq!(identity.platform_bot_username, "TestBot");
    }

    #[tokio::test]
    async fn slack_planned_text_and_raw_controls_use_the_existing_adapter_fields() {
        use crate::services::channel_platform::{MaterializedAttachment, MediaKind};
        use crate::services::channel_reply_plan::recorded_assistant_parts;
        use serde_json::json;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };

        let server = MockServer::start().await;
        let adapter = SlackAdapter::media_test_adapter(&server.uri());
        let http = reqwest::Client::new();
        let credentials = "fixture-token".into();
        let source = r"\*literal\* **bold**";
        for (version, text) in [(None, "*literal* *bold*"), (Some(3), "*literal* bold")] {
            let mut reply = recorded_assistant_parts(source, "slack", "", version)
                .unwrap()
                .remove(0);
            for thread in [None, Some("123.456")] {
                let mut expected = json!({"channel":"C123","text":text});
                if version.is_some() {
                    expected["mrkdwn"] = json!(false);
                    expected["blocks"] = json!([{"type":"rich_text","elements":[{
                        "type":"rich_text_section","elements":[
                            {"type":"text","text":"*literal* "},
                            {"type":"text","text":"bold","style":{"bold":true}}
                        ]
                    }]}]);
                }
                if let Some(thread) = thread {
                    expected["thread_ts"] = thread.into();
                }
                reply.reply_to_platform_message_id = thread.map(str::to_owned);
                Mock::given(method("POST"))
                    .and(path("/chat.postMessage"))
                    .and(body_json(expected))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(json!({"ok":true,"ts":"123.457"})),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
                assert_eq!(
                    adapter
                        .send_reply(&http, &credentials, "C123", &reply)
                        .await
                        .unwrap()
                        .as_deref(),
                    Some("123.457"),
                );
            }
        }
        Mock::given(method("POST"))
            .and(path("/chat.update"))
            .and(body_json(
                json!({"channel":"C123","ts":"123.457","text":source}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .expect(1)
            .mount(&server)
            .await;
        adapter
            .edit_reply(
                &http,
                &credentials,
                "C123",
                "123.457",
                &OutboundEdit {
                    text: Some(source.into()),
                    metadata: None,
                },
            )
            .await
            .unwrap();

        for (verb, endpoint, response) in [
            (
                "POST",
                "/files.getUploadURLExternal",
                json!({
                    "ok":true, "file_id":"F1", "upload_url":format!("{}/upload", server.uri())
                }),
            ),
            ("PUT", "/upload", json!({})),
            (
                "GET",
                "/files.info",
                json!({"ok":true,"file":{"shares":{"private":{"C123":[{"ts":"123.458"}]}}}}),
            ),
        ] {
            Mock::given(method(verb))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(response))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("POST")).and(path("/files.completeUploadExternal"))
            .and(body_json(json!({"files":[{"id":"F1"}],"channel_id":"C123","thread_ts":"123.456","initial_comment":source})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .expect(1).mount(&server).await;
        let reply = OutboundReply {
            text: None,
            reply_to_platform_message_id: Some("123.456".into()),
            metadata: None,
            attachments: vec![MaterializedAttachment {
                kind: MediaKind::File,
                bytes: bytes::Bytes::from_static(b"fixture"),
                filename: Some("fixture.txt".into()),
                mime_type: None,
                caption: Some(source.into()),
            }],
        };
        assert_eq!(
            adapter
                .send_reply(&http, &credentials, "C123", &reply)
                .await
                .unwrap()
                .as_deref(),
            Some("123.458"),
        );
    }

    #[tokio::test]
    async fn slack_rich_text_retries_only_trusted_definite_block_refusals() {
        use crate::services::channel_platform::{MaterializedAttachment, MediaKind};
        use crate::services::channel_reply_plan::assistant_parts;
        use serde_json::{Value, json};
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };

        let server = MockServer::start().await;
        let adapter = SlackAdapter::media_test_adapter(&server.uri());
        let http = reqwest::Client::new();
        let credentials = "fixture-token".into();
        for (status, body, trusted, attachment, retry, plain_refuses) in [
            (
                200,
                Some(json!({"ok":false,"error":"invalid_blocks"})),
                true,
                false,
                true,
                false,
            ),
            (
                200,
                Some(json!({"ok":false,"error":"invalid_blocks_format"})),
                true,
                false,
                true,
                false,
            ),
            (
                200,
                Some(json!({"ok":false,"error":"msg_blocks_too_long"})),
                true,
                false,
                true,
                true,
            ),
            (
                200,
                Some(json!({"ok":false,"error":"invalid_blocks"})),
                false,
                false,
                false,
                false,
            ),
            (
                200,
                Some(json!({"ok":false,"error":"invalid_blocks"})),
                true,
                true,
                false,
                false,
            ),
            (
                500,
                Some(json!({"ok":false,"error":"invalid_blocks"})),
                true,
                false,
                false,
                false,
            ),
            (
                429,
                Some(json!({"ok":false,"error":"invalid_blocks"})),
                true,
                false,
                false,
                false,
            ),
            (
                200,
                Some(json!({"error":"invalid_blocks"})),
                true,
                false,
                false,
                false,
            ),
            (
                200,
                Some(json!({"ok":false,"error":"other_error"})),
                true,
                false,
                false,
                false,
            ),
            (200, None, true, false, false, false),
        ] {
            server.reset().await;
            let mut part = assistant_parts(r"**\*\***", "slack", "").remove(0);
            // The same metadata, including its renderer marker, also models a
            // raw request attempting to authorize a fallback.
            part.metadata.as_mut().unwrap()["thread_ts"] = json!("123.456");
            if attachment {
                part.attachments.push(MaterializedAttachment {
                    kind: MediaKind::File,
                    bytes: bytes::Bytes::from_static(b"fixture"),
                    filename: None,
                    mime_type: None,
                    caption: None,
                });
            }
            let mut expected =
                json!({"channel":"C123","text":"**","thread_ts":"123.456","mrkdwn":false});
            expected["blocks"] = json!([{"type":"rich_text","elements":[{
                "type":"rich_text_section","elements":[{"type":"text","text":"**","style":{"bold":true}}]
            }]}]);
            let mut response = ResponseTemplate::new(status);
            response = match body {
                Some(body) => response.set_body_json(body),
                None => response.set_body_string("malformed"),
            };
            Mock::given(method("POST"))
                .and(path("/chat.postMessage"))
                .and(body_json(expected.clone()))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            expected.as_object_mut().unwrap().remove("blocks");
            if retry {
                let plain = if plain_refuses {
                    json!({"ok":false,"error":"invalid_blocks"})
                } else {
                    json!({"ok":true,"ts":"123.457"})
                };
                Mock::given(method("POST"))
                    .and(path("/chat.postMessage"))
                    .and(body_json(expected.clone()))
                    .respond_with(ResponseTemplate::new(200).set_body_json(plain))
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            let result = with_planned_text_part(
                trusted,
                adapter.send_reply(&http, &credentials, "C123", &part),
            )
            .await;
            assert_eq!(result.is_ok(), retry && !plain_refuses);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), if retry { 2 } else { 1 });
            if retry {
                assert_eq!(requests[1].body_json::<Value>().unwrap(), expected);
            }
            server.verify().await;
        }
    }

    #[test]
    fn update_message_body_preserves_blocks_and_omits_threading() {
        let mut edit = OutboundEdit {
            text: Some("updated".into()),
            metadata: None,
        };
        assert_eq!(
            build_update_message_body("C123", "123.456", &edit),
            serde_json::json!({
                "channel": "C123", "ts": "123.456", "text": "updated"
            })
        );
        let blocks = serde_json::json!([{ "type": "section", "text": { "type": "mrkdwn", "text": "*updated*" } }]);
        edit.metadata = Some(serde_json::json!({"blocks": blocks, "thread_ts": "ignored"}));
        assert_eq!(
            build_update_message_body("C123", "123.456", &edit),
            serde_json::json!({
                "channel": "C123", "ts": "123.456", "text": "updated", "blocks": blocks
            })
        );
    }

    #[tokio::test]
    async fn native_edit_success_and_classified_refusals() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, header, method, path},
        };
        let mut responses = vec![(serde_json::json!({"ok": true, "ts": "123.456"}), None)];
        for marker in UNREACHABLE_TARGET_MARKERS {
            responses.push((
                serde_json::json!({"ok": false, "error": marker}),
                Some(*marker),
            ));
        }
        for (response, refusal) in responses {
            let server = MockServer::start().await;
            let blocks = serde_json::json!([]);
            Mock::given(method("POST"))
                .and(path("/chat.update"))
                .and(header("Authorization", "Bearer test-token"))
                .and(body_json(serde_json::json!({"channel": "C123", "ts": "123.456", "text": "updated", "blocks": blocks})))
                .respond_with(ResponseTemplate::new(200).set_body_json(response))
                .expect(1).mount(&server).await;
            let adapter = SlackAdapter {
                base_url: server.uri(),
            };
            let result = adapter
                .edit_reply(
                    &reqwest::Client::new(),
                    &"test-token".into(),
                    "C123",
                    "123.456",
                    &OutboundEdit {
                        text: Some("updated".into()),
                        metadata: Some(serde_json::json!({"blocks": blocks})),
                    },
                )
                .await;
            if let Some(marker) = refusal {
                assert!(
                    matches!(result, Err(AppError::ChannelConversationNotReachable(reason)) if reason == format!("Slack: {marker}"))
                );
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn native_edit_preserves_http_and_body_rate_limits() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        for response in [
            ResponseTemplate::new(429).insert_header("Retry-After", "30"),
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"ok": false, "error": "ratelimited"})),
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"ok": false, "error": "rate_limited"})),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/chat.update"))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let adapter = SlackAdapter {
                base_url: server.uri(),
            };
            let result = adapter
                .edit_reply(
                    &reqwest::Client::new(),
                    &"test-token".into(),
                    "C123",
                    "123.456",
                    &OutboundEdit {
                        text: Some("updated".into()),
                        metadata: None,
                    },
                )
                .await;
            assert!(
                matches!(result, Err(AppError::ChannelPlatformError(reason)) if reason.contains("rate limit"))
            );
        }
    }

    fn make_test_bot(_signing_secret: &str) -> ChannelBot {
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
            platform: "slack".to_string(),
            label: "Test Slack Bot".to_string(),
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
            platform_bot_id: "B12345".to_string(),
            platform_bot_username: "testbot".to_string(),
            webhook_registered: true,
            webhook_secret_hash: "unused_for_slack".to_string(),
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

    fn sign(secret: &str, timestamp: i64, body: &[u8]) -> String {
        let body_str = std::str::from_utf8(body).unwrap();
        let base = format!("v0:{timestamp}:{body_str}");
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(base.as_bytes());
        format!("v0={}", hex::encode(mac.finalize().into_bytes()))
    }

    // -- platform_id ---------------------------------------------------------

    #[test]
    fn platform_id_is_slack() {
        let adapter = SlackAdapter::new();
        assert_eq!(adapter.platform_id(), "slack");
    }

    // -- handle_challenge ----------------------------------------------------

    #[test]
    fn handle_challenge_url_verification() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "token": "deprecated",
            "type": "url_verification",
            "challenge": "abc123"
        });
        let result = adapter.handle_challenge(serde_json::to_vec(&body).unwrap().as_slice());
        let resp = result.expect("expected challenge response");
        assert_eq!(resp["challenge"], "abc123");
    }

    #[test]
    fn handle_challenge_event_callback_returns_none() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": { "type": "message" }
        });
        let result = adapter.handle_challenge(serde_json::to_vec(&body).unwrap().as_slice());
        assert!(result.is_none());
    }

    #[test]
    fn handle_challenge_invalid_json_returns_none() {
        let adapter = SlackAdapter::new();
        assert!(adapter.handle_challenge(b"not json").is_none());
    }

    // -- verify_webhook ------------------------------------------------------

    #[tokio::test]
    async fn verify_webhook_valid_signature() {
        let adapter = SlackAdapter::new();
        let secret = "8f742231b10e8888abcd99yyyzzz85a5";
        let body = br#"{"type":"event_callback"}"#;
        let ts = chrono::Utc::now().timestamp();
        let bot = make_test_bot(secret);
        let secrets = PlatformVerifySecrets::from([("app_secret", secret)]);

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(SIGNATURE_HEADER, sign(secret, ts, body).parse().unwrap());
        headers.insert(TIMESTAMP_HEADER, ts.to_string().parse().unwrap());

        adapter
            .verify_webhook(&bot, Some(&secrets), &headers, body)
            .await
            .expect("valid signature should pass");
    }

    #[tokio::test]
    async fn verify_webhook_invalid_signature() {
        let adapter = SlackAdapter::new();
        let body = br#"{"type":"event_callback"}"#;
        let ts = chrono::Utc::now().timestamp();
        let bot = make_test_bot("real_secret");
        let secrets = PlatformVerifySecrets::from([("app_secret", "real_secret")]);

        let mut headers = axum::http::HeaderMap::new();
        // Sign with a different secret -> mismatch.
        headers.insert(
            SIGNATURE_HEADER,
            sign("wrong_secret", ts, body).parse().unwrap(),
        );
        headers.insert(TIMESTAMP_HEADER, ts.to_string().parse().unwrap());

        let err = adapter
            .verify_webhook(&bot, Some(&secrets), &headers, body)
            .await
            .expect_err("mismatched signature should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    #[tokio::test]
    async fn verify_webhook_missing_signature_header() {
        let adapter = SlackAdapter::new();
        let bot = make_test_bot("secret");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(TIMESTAMP_HEADER, "1700000000".parse().unwrap());
        let err = adapter
            .verify_webhook(
                &bot,
                Some(&PlatformVerifySecrets::from([("app_secret", "secret")])),
                &headers,
                b"{}",
            )
            .await
            .expect_err("missing signature should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    #[tokio::test]
    async fn verify_webhook_missing_timestamp_header() {
        let adapter = SlackAdapter::new();
        let bot = make_test_bot("secret");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(SIGNATURE_HEADER, "v0=abc".parse().unwrap());
        let err = adapter
            .verify_webhook(
                &bot,
                Some(&PlatformVerifySecrets::from([("app_secret", "secret")])),
                &headers,
                b"{}",
            )
            .await
            .expect_err("missing timestamp should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    #[tokio::test]
    async fn verify_webhook_stale_timestamp() {
        let adapter = SlackAdapter::new();
        let secret = "secret";
        let body = br#"{"type":"event_callback"}"#;
        // 10 minutes in the past, beyond the 5-minute replay window.
        let ts = chrono::Utc::now().timestamp() - 600;
        let bot = make_test_bot(secret);
        let secrets = PlatformVerifySecrets::from([("app_secret", secret)]);

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(SIGNATURE_HEADER, sign(secret, ts, body).parse().unwrap());
        headers.insert(TIMESTAMP_HEADER, ts.to_string().parse().unwrap());

        let err = adapter
            .verify_webhook(&bot, Some(&secrets), &headers, body)
            .await
            .expect_err("stale timestamp should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    #[tokio::test]
    async fn verify_webhook_missing_signing_secret() {
        let adapter = SlackAdapter::new();
        let body = b"{}";
        let ts = chrono::Utc::now().timestamp();
        // Bot without a configured signing secret (empty string).
        let bot = make_test_bot("");

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(SIGNATURE_HEADER, "v0=00".parse().unwrap());
        headers.insert(TIMESTAMP_HEADER, ts.to_string().parse().unwrap());

        let err = adapter
            .verify_webhook(&bot, None, &headers, body)
            .await
            .expect_err("missing signing secret should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    // -- parse_inbound -------------------------------------------------------

    #[tokio::test]
    async fn parse_message_text() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "team_id": "T1",
            "api_app_id": "A1",
            "event": {
                "type": "message",
                "channel": "C123",
                "user": "U999",
                "text": "Hello bot",
                "ts": "1700000000.000100"
            },
            "event_id": "Ev1",
            "event_time": 1700000000
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.platform_message_id, "1700000000.000100");
        assert_eq!(m.conversation_id, "C123");
        assert_eq!(m.conversation_type, "channel");
        assert_eq!(m.sender_platform_id, "U999");
        assert_eq!(m.content_type, "text");
        assert_eq!(m.text.as_deref(), Some("Hello bot"));
        assert!(m.thread_id.is_none());
        assert!(m.reply_to_platform_message_id.is_none());
    }

    #[tokio::test]
    async fn parse_app_mention() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "app_mention",
                "channel": "C42",
                "user": "U42",
                "text": "<@U_BOT> hello",
                "ts": "1700000001.000200"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text.as_deref(), Some("<@U_BOT> hello"));
    }

    #[tokio::test]
    async fn parse_thread_reply() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "channel": "C7",
                "user": "U7",
                "text": "in-thread reply",
                "ts": "1700000010.000400",
                "thread_ts": "1700000005.000300"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.thread_id.as_deref(), Some("1700000005.000300"));
        assert_eq!(
            m.reply_to_platform_message_id.as_deref(),
            Some("1700000005.000300")
        );
    }

    #[tokio::test]
    async fn parse_thread_root_no_reply_to() {
        let adapter = SlackAdapter::new();
        // Slack sends `thread_ts == ts` for the parent message of an
        // existing thread; we should set thread_id but not reply_to.
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "channel": "C7",
                "user": "U7",
                "text": "thread root",
                "ts": "1700000020.000500",
                "thread_ts": "1700000020.000500"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        let m = &msgs[0];
        assert_eq!(m.thread_id.as_deref(), Some("1700000020.000500"));
        assert!(m.reply_to_platform_message_id.is_none());
    }

    #[tokio::test]
    async fn parse_skips_bot_message() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "subtype": "bot_message",
                "channel": "C1",
                "bot_id": "B1",
                "text": "from another bot",
                "ts": "1700000030.000000"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(
            msgs.is_empty(),
            "bot messages must be ignored to avoid loops"
        );
    }

    #[tokio::test]
    async fn parse_skips_message_with_bot_id_only() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "channel": "C1",
                "bot_id": "B1",
                "text": "no subtype but bot_id present",
                "ts": "1700000031.000000"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_skips_edits_and_deletes() {
        let adapter = SlackAdapter::new();
        for subtype in ["message_changed", "message_deleted", "channel_join"] {
            let body = serde_json::json!({
                "type": "event_callback",
                "event": {
                    "type": "message",
                    "subtype": subtype,
                    "channel": "C1",
                    "user": "U1",
                    "text": "ignored",
                    "ts": "1700000040.000000"
                }
            });
            let raw = serde_json::to_vec(&body).unwrap();
            let msgs = adapter.parse_inbound(&raw).await.unwrap();
            assert!(msgs.is_empty(), "subtype {subtype} must be ignored");
        }
    }

    #[tokio::test]
    async fn parse_file_share_with_image() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "subtype": "file_share",
                "channel": "C1",
                "user": "U1",
                "text": "look at this",
                "ts": "1700000050.000000",
                "files": [
                    {
                        "id": "F1",
                        "name": "screenshot.png",
                        "mimetype": "image/png",
                        "url_private": "https://files.slack.com/private/screenshot.png",
                        "size": 12345
                    }
                ]
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.content_type, "image");
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].content_type, "image");
        assert_eq!(m.attachments[0].filename.as_deref(), Some("screenshot.png"));
        assert_eq!(m.attachments[0].mime_type.as_deref(), Some("image/png"));
        assert_eq!(m.attachments[0].size_bytes, Some(12345));
        assert_eq!(
            m.attachments[0].url,
            "https://files.slack.com/private/screenshot.png"
        );
    }

    #[tokio::test]
    async fn parse_url_verification_returns_empty() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "url_verification",
            "challenge": "abc"
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_non_event_callback_returns_empty() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({ "type": "block_actions" });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_invalid_json_returns_error() {
        let adapter = SlackAdapter::new();
        let result = adapter.parse_inbound(b"not json").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn parse_dm_conversation_type() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "channel": "D123",
                "user": "U1",
                "text": "dm",
                "ts": "1700000060.000000"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].conversation_type, "private");
    }

    #[tokio::test]
    async fn parse_group_conversation_type() {
        let adapter = SlackAdapter::new();
        let body = serde_json::json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "channel": "G555",
                "user": "U1",
                "text": "group",
                "ts": "1700000061.000000"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert_eq!(msgs[0].conversation_type, "group");
    }

    // -- conversation type / content type ------------------------------------

    #[test]
    fn conversation_type_mapping() {
        assert_eq!(map_conversation_type("D123"), "private");
        assert_eq!(map_conversation_type("C123"), "channel");
        assert_eq!(map_conversation_type("G123"), "group");
        assert_eq!(map_conversation_type("Q123"), "group");
        assert_eq!(map_conversation_type(""), "group");
    }

    #[test]
    fn content_type_detection() {
        assert_eq!(
            detect_content_type(&serde_json::json!({ "text": "hi" })),
            "text"
        );
        assert_eq!(detect_content_type(&serde_json::json!({})), "unknown");
        assert_eq!(
            detect_content_type(&serde_json::json!({
                "files": [{ "mimetype": "image/png" }]
            })),
            "image"
        );
        assert_eq!(
            detect_content_type(&serde_json::json!({
                "files": [{ "mimetype": "audio/mp3" }]
            })),
            "audio"
        );
        assert_eq!(
            detect_content_type(&serde_json::json!({
                "files": [{ "mimetype": "video/mp4" }]
            })),
            "video"
        );
        assert_eq!(
            detect_content_type(&serde_json::json!({
                "files": [{ "mimetype": "application/pdf" }]
            })),
            "file"
        );
    }

    // -- send_reply thread_ts selection --------------------------------------
    //
    // These tests pin the priority order used to populate Slack's `thread_ts`
    // field. The relay surfaces the inbound thread root in
    // `metadata.thread_ts`, so it must win over `reply_to_platform_message_id`
    // (which can carry a child reply's `ts`, not the thread root).

    // Exercise the production payload builder without a network request.
    #[test]
    fn send_reply_prefers_metadata_thread_ts_over_message_id() {
        // Inbound was a reply *inside* a thread: the relay sets
        // `metadata.thread_ts` to the root and `reply_to_platform_message_id`
        // to the child's `ts`. Slack must thread off the root, not the child.
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("answer".to_string()),
            reply_to_platform_message_id: Some("1700000010.000400".to_string()),
            metadata: Some(serde_json::json!({ "thread_ts": "1700000005.000300" })),
        };
        let body = build_post_message_body(&reply, "C1");
        assert_eq!(body["thread_ts"], "1700000005.000300");
    }

    #[test]
    fn send_reply_falls_back_to_message_id_when_no_metadata() {
        // No metadata.thread_ts (e.g. agent ignored callback fields). Use the
        // explicit reply target so Slack at least attaches the reply to the
        // same parent thread.
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("answer".to_string()),
            reply_to_platform_message_id: Some("1700000010.000400".to_string()),
            metadata: None,
        };
        let body = build_post_message_body(&reply, "C1");
        assert_eq!(body["thread_ts"], "1700000010.000400");
    }

    #[test]
    fn send_reply_omits_thread_ts_for_top_level_reply() {
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("hi".to_string()),
            reply_to_platform_message_id: None,
            metadata: None,
        };
        let body = build_post_message_body(&reply, "C1");
        assert!(body.get("thread_ts").is_none());
    }

    #[test]
    fn send_reply_passes_through_blocks_metadata() {
        let blocks = serde_json::json!([{ "type": "section", "text": { "type": "mrkdwn", "text": "*hi*" } }]);
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("fallback".to_string()),
            reply_to_platform_message_id: None,
            metadata: Some(serde_json::json!({ "blocks": blocks.clone() })),
        };
        let body = build_post_message_body(&reply, "C1");
        assert_eq!(body["blocks"], blocks);
    }

    // -- rate limit handling -------------------------------------------------
    //
    // Slack signals backpressure two different ways on chat.postMessage:
    //   1. HTTP 429 with a `Retry-After: <seconds>` header.
    //   2. HTTP 200 with `{"ok": false, "error": "ratelimited"}`.
    // Both must surface as a clearly-labeled error so the relay / agent can
    // reason about retry timing. The adapter does NOT auto-retry — that's an
    // agent-level decision since Slack replies are time-sensitive.

    #[test]
    fn parse_retry_after_reads_seconds() {
        let hv = axum::http::HeaderValue::from_static("7");
        assert_eq!(parse_retry_after(Some(&hv)), Some(7));
    }

    #[test]
    fn parse_retry_after_handles_missing_header() {
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn parse_retry_after_rejects_non_numeric() {
        // Slack docs specify integer seconds; HTTP-date form isn't used.
        let hv = axum::http::HeaderValue::from_static("Tue, 15 Nov 1994 08:12:31 GMT");
        assert_eq!(parse_retry_after(Some(&hv)), None);
    }

    #[test]
    fn parse_retry_after_caps_absurd_values() {
        let hv = axum::http::HeaderValue::from_static("99999");
        assert_eq!(parse_retry_after(Some(&hv)), Some(3600));
    }

    #[test]
    fn slack_rate_limited_includes_retry_window() {
        let err = slack_rate_limited("HTTP 429", Some(30));
        match err {
            AppError::ChannelPlatformError(msg) => {
                assert!(msg.contains("rate limited"), "msg was: {msg}");
                assert!(msg.contains("30s"), "msg was: {msg}");
                assert!(msg.contains("HTTP 429"), "msg was: {msg}");
            }
            other => panic!("expected ChannelPlatformError, got {other:?}"),
        }
    }

    #[test]
    fn slack_rate_limited_without_retry_window() {
        let err = slack_rate_limited("ratelimited", None);
        match err {
            AppError::ChannelPlatformError(msg) => {
                assert!(msg.contains("rate limited"));
                assert!(msg.contains("retry later"));
                assert!(msg.contains("ratelimited"));
            }
            other => panic!("expected ChannelPlatformError, got {other:?}"),
        }
    }
    #[test]
    fn upstream_target_refusals_are_classified_and_other_diagnostics_are_bounded() {
        for marker in UNREACHABLE_TARGET_MARKERS {
            let description = format!("{marker}: private message content");
            let error = crate::services::channel_platform::classify_upstream_refusal(
                "slack",
                &description,
                UNREACHABLE_TARGET_MARKERS,
            );
            assert!(matches!(
                error,
                AppError::ChannelConversationNotReachable(_)
            ));
            assert!(!error.to_string().contains("private message content"));
        }
        for description in ["invalid_blocks".to_string(), "界".repeat(201)] {
            let error = crate::services::channel_platform::classify_upstream_refusal(
                "slack",
                &description,
                UNREACHABLE_TARGET_MARKERS,
            );
            let expected: String = description.chars().take(200).collect();
            assert!(matches!(error, AppError::ChannelPlatformError(detail)
                if detail == format!("slack send failed: {expected}")));
        }
    }
}

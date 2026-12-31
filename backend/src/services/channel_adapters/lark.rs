//! Lark / Feishu platform adapter for the Channel Bot Relay system.
//!
//! A single [`LarkFamilyAdapter`] struct serves both Lark (international) and
//! Feishu (China mainland) by parameterising the API base URL and platform
//! identifier. The two platforms share the same webhook format, event schema,
//! and REST API shape -- only the hostname differs.
//!
//! Webhook verification follows Lark / Feishu's actual Event Subscription
//! contract: every payload carries a Verification Token, and Encrypt Key is
//! optional. When Encrypt Key is configured, the request body is wrapped as
//! `{"encrypt":"..."}` and the raw request body must be signature-checked
//! before AES-256-CBC decryption, token validation, or event parsing.
//!
//! Message parsing handles the standard `im.message.receive_v1` event schema,
//! interactive card callbacks via `card.action.trigger`, and the
//! `url_verification` challenge flow after verification and optional
//! decryption.
//!
//! Tenant token acquisition goes through the generic
//! [`provider_token_exchange_service`] helpers so the channel adapter and
//! the proxy's `token_exchange` auth method share one in-memory cache with
//! per-key single-flight.

const UNREACHABLE_TARGET_MARKERS: &[&str] = &[
    "bot can not be outside the group",
    "bot/user can not be out of the chat",
    "bot is not in the chat",
    "bot is not a member",
    "bot is not in the group",
    "not in the chat",
    "not a member of the chat",
    "chat is dissolved",
    "chat not found",
    "chat does not exist",
];

#[path = "lark_thread.rs"]
mod thread;

#[path = "lark_filename.rs"]
mod filename;
#[path = "lark_post.rs"]
mod post;
pub use post::{PostContent, parse_post};

/// Retention may use a valid secondary name while the historical native file
/// callback continues to expose its raw first field.
pub(crate) fn effective_file_name(raw: &serde_json::Value) -> Option<String> {
    let message = raw.pointer("/event/message")?;
    if !matches!(
        message.get("message_type")?.as_str()?,
        "file" | "audio" | "media" | "video"
    ) {
        return None;
    }
    let content: serde_json::Value =
        serde_json::from_str(message.get("content")?.as_str()?).ok()?;
    filename::selector(&content)
}

/// Read only the authenticated native post; normalized callback content stays unchanged.
pub fn post_from_raw(raw: &serde_json::Value, bot_open_id: Option<&str>) -> Option<PostContent> {
    let message = raw.pointer("/event/message")?;
    if message.get("message_type")?.as_str()? != "post" {
        return None;
    }
    let content: serde_json::Value =
        serde_json::from_str(message.get("content")?.as_str()?).ok()?;
    parse_post(
        &content,
        message
            .get("mentions")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default(),
        bot_open_id,
    )
}

fn embedded_attachments(
    base_url: &str,
    raw: &serde_json::Value,
    message_id: &str,
) -> (Vec<crate::models::channel_message::StoredAttachment>, usize) {
    let Some(post) = post_from_raw(raw, None) else {
        return (Vec::new(), 0);
    };
    let items = post
        .attachments
        .into_iter()
        .map(|mut item| {
            item.platform_message_id = Some(message_id.into());
            let key = item.image_key.as_deref().or(item.file_key.as_deref());
            if let Some(key) = key {
                item.provider_ref = lark_resource_url(
                    base_url,
                    message_id,
                    key,
                    if item.content_type == "image" {
                        "image"
                    } else {
                        "file"
                    },
                );
            }
            item
        })
        .collect();
    (items, post.omitted)
}

use crate::services::channel_media_service as media;
use crate::services::channel_platform::{FetchedMedia, MediaCapabilities, MediaKind};

use std::sync::Arc;

use aes::Aes256;
use base64::Engine;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::errors::{AppError, AppResult};
use crate::models::channel_bot::ChannelBot;
use crate::models::downstream_service::{CredentialFieldSpec, TokenExchangeConfig};
use crate::services::channel_platform::{
    BotIdentity, InboundAttachment, InboundMessage, OutboundEdit, OutboundReply, PlatformAdapter,
    PlatformVerifySecrets, PreparedWebhook,
};
use crate::services::provider_token_exchange_service::{self, TokenExchangeCache};

type Aes256CbcDec = cbc::Decryptor<Aes256>;

/// Lark / Feishu scope keys this adapter relies on for inbound + outbound
/// message handling. Used to pre-select the right checkboxes when we hand
/// the user a permission setup link (see `services::lark_permission`).
///
/// Keep in sync with the Lark/Feishu open APIs this file actually calls:
/// - `im.message.receive_v1` event subscription → `im:message`
/// - `POST /open-apis/im/v1/messages` (text + interactive cards) →
///   `im:message:send_as_bot`
///
/// `card.action.trigger` callbacks ride on the same event subscription as
/// inbound messages, so they don't need their own scope.
pub const REQUIRED_BOT_SCOPES: &[&str] = &["im:message", "im:message:send_as_bot", "im:resource"];

/// Build the `TokenExchangeConfig` that matches Lark / Feishu's tenant
/// token endpoint. Shared with the proxy catalog seeds so there is exactly
/// one definition in the tree.
pub fn lark_family_token_exchange_config() -> TokenExchangeConfig {
    TokenExchangeConfig {
        endpoint: "{base_url}/open-apis/auth/v3/tenant_access_token/internal".to_string(),
        request_encoding: "json".to_string(),
        request_template: serde_json::json!({
            "app_id": "$app_id",
            "app_secret": "$app_secret",
        }),
        token_response_path: "tenant_access_token".to_string(),
        ttl_response_path: Some("expire".to_string()),
        default_ttl_secs: 7200,
        injection: "bearer".to_string(),
        error_code_path: Some("code".to_string()),
        error_message_path: Some("msg".to_string()),
        credential_fields: vec![
            CredentialFieldSpec {
                name: "app_id".to_string(),
                label: "App ID".to_string(),
                placeholder: Some("cli_a940e30bf3b89eea".to_string()),
                secret: false,
            },
            CredentialFieldSpec {
                name: "app_secret".to_string(),
                label: "App Secret".to_string(),
                placeholder: None,
                secret: true,
            },
        ],
    }
}

/// Lark / Feishu platform adapter.
///
/// Created via [`LarkFamilyAdapter::lark()`] or [`LarkFamilyAdapter::feishu()`].
pub struct LarkFamilyAdapter {
    base_url: String,
    platform: String,
    token_exchange_cache: Arc<TokenExchangeCache>,
}

impl LarkFamilyAdapter {
    /// Create an adapter for the international Lark platform.
    pub fn lark(token_exchange_cache: Arc<TokenExchangeCache>) -> Self {
        Self {
            base_url: "https://open.larksuite.com".to_string(),
            platform: "lark".to_string(),
            token_exchange_cache,
        }
    }

    /// Create an adapter for the China mainland Feishu platform.
    pub fn feishu(token_exchange_cache: Arc<TokenExchangeCache>) -> Self {
        Self {
            base_url: "https://open.feishu.cn".to_string(),
            platform: "feishu".to_string(),
            token_exchange_cache,
        }
    }

    /// Exchange app credentials for a tenant access token via the shared
    /// process-wide cache. Multiple concurrent callers for the same app
    /// coalesce into a single HTTP round-trip (see `TokenExchangeCache`).
    async fn get_tenant_access_token(
        &self,
        http: &reqwest::Client,
        app_id: &str,
        app_secret: &str,
    ) -> AppResult<zeroize::Zeroizing<String>> {
        self.get_tenant_access_token_for(http, app_id, app_secret, false)
            .await
    }

    async fn get_tenant_access_token_for(
        &self,
        http: &reqwest::Client,
        app_id: &str,
        app_secret: &str,
        registration: bool,
    ) -> AppResult<zeroize::Zeroizing<String>> {
        let config = lark_family_token_exchange_config();
        let credential_map = crate::crypto::secret_json::SecretJson(serde_json::json!({
            "app_id": app_id, "app_secret": app_secret,
        }));
        let credential_json = crate::crypto::secret_json::to_secret_string(&credential_map)
            .map_err(|_| AppError::Internal("Invalid token_exchange credential".into()))?;

        if registration {
            // A previously valid secret may have been revoked since the cache fill.
            let fresh = provider_token_exchange_service::fetch_exchange_token_with_response_check(
                    http, &self.base_url, &config, &credential_map,
                    |response| super::check_token_verification_status(
                        response,
                        &format!("{} credential verification", self.platform),
                        &format!("{} rejected the app credentials. Check the App ID and App Secret in the developer console and try again.", self.display_name()),
                    ),
                ).await?;
            if fresh.token.trim().is_empty() {
                return Err(AppError::ChannelPlatformError(
                    "Missing tenant token".into(),
                ));
            }
            return Ok(fresh.token);
        }

        if super::workspace_post() {
            let key = provider_token_exchange_service::cache_key(
                &self.base_url,
                &credential_json,
                &config,
            );
            return self
                .token_exchange_cache
                .get_or_fetch(&key, || {
                    provider_token_exchange_service::fetch_exchange_token_with_response_check(
                        http,
                        &self.base_url,
                        &config,
                        &credential_map,
                        |response| {
                            if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                                return Err(AppError::RateLimitedWithRetry {
                                    retry_after: super::retry_after(response),
                                });
                            }
                            Ok(())
                        },
                    )
                })
                .await;
        }

        provider_token_exchange_service::get_cached_exchange_token(
            &self.token_exchange_cache,
            http,
            &self.base_url,
            &credential_json,
            &config,
            &credential_map,
        )
        .await
    }

    fn prepare_lark_webhook(
        &self,
        bot: &ChannelBot,
        secrets: Option<&PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> AppResult<PreparedWebhook> {
        let raw_payload = parse_lark_payload(body, "invalid Lark/Feishu webhook JSON")?;
        let configured_encrypt_key = secrets.and_then(|s| s.get("encrypt_key"));

        let (effective_body, effective_payload) = if let Some(encrypt_value) =
            extract_encrypt_value(&raw_payload)
        {
            let encrypt_key = configured_encrypt_key.ok_or_else(|| {
                AppError::ChannelWebhookVerificationFailed(
                    "encrypt key not configured for bot".to_string(),
                )
            })?;
            verify_signed_request(headers, encrypt_key, body)?;
            let decrypted_body = decrypt_event_body(encrypt_key, encrypt_value)?;
            let decrypted_payload = parse_lark_payload(
                &decrypted_body,
                "invalid decrypted Lark/Feishu webhook JSON",
            )?;
            (decrypted_body, decrypted_payload)
        } else {
            if configured_encrypt_key.is_some() {
                return Err(AppError::ChannelWebhookVerificationFailed(
                    "encrypt key configured for bot but webhook payload was plaintext".to_string(),
                ));
            }
            (body.to_vec(), raw_payload)
        };

        verify_lark_token(bot, secrets, &effective_payload)?;

        let challenge_response = if is_url_verification(&effective_payload) {
            let challenge = effective_payload
                .get("challenge")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    AppError::ChannelWebhookVerificationFailed(
                        "missing challenge in url_verification payload".to_string(),
                    )
                })?;
            Some(serde_json::json!({ "challenge": challenge }))
        } else {
            None
        };

        Ok(PreparedWebhook {
            activate_bot: true,
            body: effective_body,
            challenge_response,
        })
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

// Official references used for this verifier:
// - Feishu Event Subscription security docs:
//   https://open.feishu.cn/document/server-docs/event-subscription-guide/event-subscription-configure-/encrypt-key-encryption-configuration-case?lang=en-US
//   Authenticate the raw request body without decrypting first, then decrypt
//   only after the signature passes.
//   Signature = hex(SHA256(X-Lark-Request-Timestamp + X-Lark-Request-Nonce + encrypt_key + raw_body_bytes)).
// - Same doc for encrypted events:
//   the request body is {"encrypt":"..."}; base64-decode it, use the first 16 bytes as IV,
//   derive the AES-256-CBC key as SHA256(encrypt_key), then remove PKCS7 padding.

fn parse_lark_payload(body: &[u8], context: &str) -> AppResult<serde_json::Value> {
    serde_json::from_slice(body)
        .map_err(|_| AppError::ChannelWebhookVerificationFailed(context.to_string()))
}

fn extract_encrypt_value(payload: &serde_json::Value) -> Option<&str> {
    payload.get("encrypt").and_then(|value| value.as_str())
}

fn extract_verification_token(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("header")
        .and_then(|header| header.get("token"))
        .and_then(|value| value.as_str())
        .or_else(|| payload.get("token").and_then(|value| value.as_str()))
}

fn is_url_verification(payload: &serde_json::Value) -> bool {
    payload.get("type").and_then(|value| value.as_str()) == Some("url_verification")
}

fn constant_time_eq(expected: &str, actual: &str) -> bool {
    expected.as_bytes().ct_eq(actual.as_bytes()).into()
}

fn verification_token_from_secrets<'a>(
    bot: &ChannelBot,
    secrets: Option<&'a PlatformVerifySecrets>,
) -> AppResult<&'a str> {
    secrets
        .and_then(|value| value.get("verification_token"))
        .ok_or_else(|| {
            AppError::ValidationError(format!(
                "{} verification token not configured for bot {}; PATCH /api/v1/channel-bots/{} with verification_token",
                bot.platform, bot.id, bot.id
            ))
        })
}

fn verify_lark_token(
    bot: &ChannelBot,
    secrets: Option<&PlatformVerifySecrets>,
    payload: &serde_json::Value,
) -> AppResult<()> {
    let expected = verification_token_from_secrets(bot, secrets)?;
    let provided = extract_verification_token(payload).ok_or_else(|| {
        AppError::ChannelWebhookVerificationFailed(
            "missing verification token in Lark/Feishu webhook payload".to_string(),
        )
    })?;

    if constant_time_eq(expected, provided) {
        Ok(())
    } else {
        Err(AppError::ChannelWebhookVerificationFailed(
            "Lark/Feishu verification token mismatch".to_string(),
        ))
    }
}

fn verify_signed_request(
    headers: &axum::http::HeaderMap,
    encrypt_key: &str,
    body: &[u8],
) -> AppResult<()> {
    let signature = headers
        .get("x-lark-signature")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            AppError::ChannelWebhookVerificationFailed(
                "missing X-Lark-Signature header".to_string(),
            )
        })?;

    let timestamp = headers
        .get("x-lark-request-timestamp")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            AppError::ChannelWebhookVerificationFailed(
                "missing X-Lark-Request-Timestamp header".to_string(),
            )
        })?;

    let nonce = headers
        .get("x-lark-request-nonce")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            AppError::ChannelWebhookVerificationFailed(
                "missing X-Lark-Request-Nonce header".to_string(),
            )
        })?;

    let mut signed_bytes =
        Vec::with_capacity(timestamp.len() + nonce.len() + encrypt_key.len() + body.len());
    signed_bytes.extend_from_slice(timestamp.as_bytes());
    signed_bytes.extend_from_slice(nonce.as_bytes());
    signed_bytes.extend_from_slice(encrypt_key.as_bytes());
    signed_bytes.extend_from_slice(body);
    let expected = hex::encode(Sha256::digest(&signed_bytes));

    if constant_time_eq(&expected, signature) {
        Ok(())
    } else {
        Err(AppError::ChannelWebhookVerificationFailed(
            "Lark/Feishu signature verification failed".to_string(),
        ))
    }
}

fn decrypt_event_body(encrypt_key: &str, encrypted_body: &str) -> AppResult<Vec<u8>> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encrypted_body)
        .map_err(|_| {
            AppError::ChannelWebhookVerificationFailed(
                "invalid base64 in encrypted Lark/Feishu payload".to_string(),
            )
        })?;

    let Some((iv, ciphertext)) = decoded
        .split_first_chunk::<16>()
        .filter(|(_, data)| !data.is_empty())
    else {
        return Err(AppError::ChannelWebhookVerificationFailed(
            "encrypted Lark/Feishu payload is too short".to_string(),
        ));
    };

    let key = Sha256::digest(encrypt_key.as_bytes());
    let mut buffer = ciphertext.to_vec();
    let plaintext = Aes256CbcDec::new(&key, iv.into())
        .decrypt_padded::<Pkcs7>(&mut buffer)
        .map_err(|_| {
            AppError::ChannelWebhookVerificationFailed(
                "failed to decrypt Lark/Feishu payload".to_string(),
            )
        })?;

    Ok(plaintext.to_vec())
}

/// Map Lark `chat_type` string to our normalized conversation type.
fn map_conversation_type(chat_type: &str) -> &'static str {
    match chat_type {
        "p2p" => "private",
        "group" => "group",
        _ => "group",
    }
}

/// Extract the text content from a Lark message content JSON string.
///
/// Lark sends `message.content` as a JSON-encoded string, e.g.
/// `"{\"text\":\"hello\"}"`. This helper double-parses and extracts the
/// `text` field.
fn extract_text_content(content_str: &str) -> Option<String> {
    let inner: serde_json::Value = serde_json::from_str(content_str).ok()?;
    inner.get("text").and_then(|v| v.as_str()).map(String::from)
}

fn parse_message_content(content_str: Option<&str>) -> Option<serde_json::Value> {
    serde_json::from_str(content_str?).ok()
}

fn lark_resource_url(
    base_url: &str,
    message_id: &str,
    resource_key: &str,
    resource_type: &str,
) -> String {
    format!(
        "{}/open-apis/im/v1/messages/{}/resources/{}?type={}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(message_id),
        urlencoding::encode(resource_key),
        urlencoding::encode(resource_type),
    )
}

/// Extract provider-scoped attachment handles from Lark/Feishu message
/// content. The returned `url` is the authenticated message-resource endpoint
/// path; callers still need the bot tenant token to fetch the body.
fn extract_attachments(
    base_url: &str,
    message_id: &str,
    message_type: &str,
    content: Option<&serde_json::Value>,
) -> Vec<InboundAttachment> {
    let Some(content) = content else {
        return Vec::new();
    };

    match message_type {
        "image" => content
            .get("image_key")
            .and_then(|v| v.as_str())
            .filter(|key| !key.is_empty())
            .map(|image_key| {
                vec![InboundAttachment {
                    content_type: "image".to_string(),
                    url: lark_resource_url(base_url, message_id, image_key, "image"),
                    platform_message_id: Some(message_id.to_string()),
                    file_key: None,
                    image_key: Some(image_key.to_string()),
                    filename: filename::selector(content),
                    mime_type: None,
                    size_bytes: None,
                }]
            })
            .unwrap_or_default(),
        "file" | "audio" | "media" | "video" => content
            .get("file_key")
            .and_then(|v| v.as_str())
            .filter(|key| !key.is_empty())
            .map(|file_key| {
                let content_type = detect_content_type(message_type);
                vec![InboundAttachment {
                    content_type: content_type.to_string(),
                    url: lark_resource_url(base_url, message_id, file_key, "file"),
                    platform_message_id: Some(message_id.to_string()),
                    file_key: Some(file_key.to_string()),
                    image_key: None,
                    // Preserve the existing raw callback metadata contract.
                    // Effective download/upload names are sanitized later.
                    filename: content
                        .get("file_name")
                        .or_else(|| content.get("name"))
                        .and_then(|value| value.as_str())
                        .map(String::from),
                    mime_type: None,
                    size_bytes: content.get("file_size").and_then(|v| v.as_u64()),
                }]
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Build `(msg_type, content)` for Lark's `im.v1.messages` send endpoint.
///
/// If `reply.metadata` contains a `"card"` key, sends as an interactive
/// Feishu Card (JSON 2.0 format) with `msg_type = "interactive"`. The card
/// JSON is passed through as-is; Feishu validates it server-side.
///
/// Otherwise falls back to a plain text message wrapping `reply.text`.
fn build_message_body(
    text: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> (&'static str, String) {
    if let Some(metadata) = metadata
        && let Some(card) = metadata.get("card")
    {
        return ("interactive", card.to_string());
    }

    let text = text.unwrap_or("");
    ("text", serde_json::json!({ "text": text }).to_string())
}

fn build_addressed_message_body(conversation_id: &str, reply: &OutboundReply) -> serde_json::Value {
    let (msg_type, content) = build_send_body(reply);
    serde_json::json!({ "receive_id": conversation_id, "msg_type": msg_type, "content": content })
}

fn build_send_body(reply: &OutboundReply) -> (&'static str, String) {
    build_message_body(reply.text.as_deref(), reply.metadata.as_ref())
}

fn build_edit_request(edit: &OutboundEdit) -> (reqwest::Method, serde_json::Value) {
    if let Some(metadata) = edit.metadata.as_ref()
        && let Some(card) = metadata.get("card")
    {
        return (
            reqwest::Method::PATCH,
            serde_json::json!({
                "content": card.to_string(),
            }),
        );
    }

    let (_msg_type, content) = build_message_body(edit.text.as_deref(), edit.metadata.as_ref());
    (
        reqwest::Method::PUT,
        serde_json::json!({
            "msg_type": "text",
            "content": content,
        }),
    )
}

/// Classify documented Feishu/Lark edit errors into NyxID error buckets.
///
/// Verified against the current official Feishu markdown docs:
/// - Text/post edit (`PUT /im/v1/messages/{message_id}`):
///   https://open.feishu.cn/document/server-docs/im-v1/message/update.md
/// - Card edit (`PATCH /im/v1/messages/{message_id}`):
///   https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/patch.md
///
/// Specifically mapped codes:
/// - `230020`: frequency limit -> `RateLimited`
/// - `230011`, `230031`, `230050`, `230071`, `230072`, `230073`, `230074`,
///   `230075`, `230110`: message state / editability conflicts -> `Conflict`
/// - `230001`, `230022`, `230025`, `230028`, `230054`, `230099`: invalid
///   request or invalid content -> `ValidationError`
///
/// Intentionally not specialized:
/// - `230002` appears only in the text/post edit doc and is documented as
///   "The bot can not be outside the group", not message-not-found.
/// - Any code not listed above falls back to `ChannelPlatformError` so we do
///   not invent classifications beyond what the official docs support.
fn classify_edit_error(platform: &str, code: i64, msg: &str) -> AppError {
    match code {
        230020 => AppError::RateLimited,
        230011 | 230031 | 230050 | 230071 | 230072 | 230073 | 230074 | 230075 | 230110 => {
            AppError::Conflict(format!("{platform} refused edit (code {code}): {msg}"))
        }
        230001 | 230022 | 230025 | 230028 | 230054 | 230099 => {
            AppError::ValidationError(format!("{platform} refused edit (code {code}): {msg}"))
        }
        _ => AppError::ChannelPlatformError(format!(
            "{platform} edit message failed (code {code}): {msg}"
        )),
    }
}

/// Detect the content type from the Lark `message_type` field.
fn detect_content_type(message_type: &str) -> &'static str {
    match message_type {
        "text" => "text",
        "image" => "image",
        "file" => "file",
        "audio" => "audio",
        "video" | "media" => "video",
        "interactive" => "text",
        _ => "unknown",
    }
}

/// Parse an `im.message.receive_v1` event into an [`InboundMessage`].
fn parse_message_event(
    base_url: &str,
    event: &serde_json::Value,
    raw: serde_json::Value,
) -> Option<InboundMessage> {
    let message = event.get("message")?;
    let message_id = message.get("message_id")?.as_str()?;
    let chat_id = message.get("chat_id")?.as_str()?;
    let chat_type = message
        .get("chat_type")
        .and_then(|v| v.as_str())
        .unwrap_or("group");

    let message_type = message
        .get("message_type")
        .and_then(|v| v.as_str())
        .unwrap_or("text");

    let content_str = message.get("content").and_then(|v| v.as_str());
    let parsed_content = parse_message_content(content_str);
    let text = content_str.and_then(extract_text_content);
    let attachments =
        extract_attachments(base_url, message_id, message_type, parsed_content.as_ref());

    let (embedded_attachments, embedded_attachments_omitted) =
        embedded_attachments(base_url, &raw, message_id);

    let sender = event.get("sender");
    let sender_id = sender
        .and_then(|s| s.get("sender_id"))
        .and_then(|s| s.get("open_id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let sender_name = sender
        .and_then(|s| s.get("sender_id"))
        .and_then(|s| s.get("name"))
        .and_then(|v| v.as_str())
        .map(String::from);

    let reply_to = message
        .get("parent_id")
        .and_then(|v| v.as_str())
        .map(String::from);

    let thread_id = message
        .get("thread_id")
        .and_then(|v| v.as_str())
        .map(String::from);

    Some(InboundMessage {
        embedded_attachments,
        embedded_attachments_omitted,
        platform_message_id: message_id.to_string(),
        conversation_id: chat_id.to_string(),
        conversation_type: map_conversation_type(chat_type).to_string(),
        sender_platform_id: sender_id,
        sender_display_name: sender_name,
        content_type: detect_content_type(message_type).to_string(),
        text,
        attachments,
        reply_to_platform_message_id: reply_to,
        thread_id,
        raw_data: raw,
    })
}

/// Parse a `card.action.trigger` event into an [`InboundMessage`].
fn parse_card_action_event(
    header: &serde_json::Value,
    event: &serde_json::Value,
    raw: serde_json::Value,
) -> Option<InboundMessage> {
    let context = event.get("context")?;
    let chat_id = context.get("open_chat_id").and_then(|v| v.as_str())?;
    let chat_type = context
        .get("chat_type")
        .and_then(|v| v.as_str())
        .unwrap_or("group");

    let action = event.get("action");
    let text = serde_json::to_string(&serde_json::json!({
        "tag": action.and_then(|a| a.get("tag")).and_then(|v| v.as_str()),
        "value": action.and_then(|a| a.get("value")).cloned(),
        "form_value": action.and_then(|a| a.get("form_value")).cloned(),
        "open_message_id": context.get("open_message_id").and_then(|v| v.as_str()),
    }))
    .ok()?;

    let sender_id = event
        .get("operator")
        .and_then(|o| o.get("open_id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let sender_name = event
        .get("operator")
        .and_then(|o| o.get("name"))
        .and_then(|v| v.as_str())
        .map(String::from);

    let reply_to = context
        .get("open_message_id")
        .and_then(|v| v.as_str())
        .map(String::from);

    Some(InboundMessage {
        embedded_attachments: Vec::new(),
        embedded_attachments_omitted: 0,
        platform_message_id: header.get("event_id").and_then(|v| v.as_str())?.to_string(),
        conversation_id: chat_id.to_string(),
        conversation_type: map_conversation_type(chat_type).to_string(),
        sender_platform_id: sender_id,
        sender_display_name: sender_name,
        content_type: "card_action".to_string(),
        text: Some(text),
        attachments: Vec::new(),
        reply_to_platform_message_id: reply_to,
        thread_id: None,
        raw_data: raw,
    })
}

// ---------------------------------------------------------------------------
// PlatformAdapter implementation
// ---------------------------------------------------------------------------

pub(crate) fn lark_registration() -> super::super::channel_platform::RegistrationDescriptor {
    use super::super::channel_registration::{
        BOT_TOKEN_FIELD, RegistrationDescriptor, RegistrationField,
    };
    RegistrationDescriptor {
        required_suffix: " for Lark/Feishu",
        unsupported_patch_message: None,
        token_fields: &["app_id", "app_secret"],
        fields: &[
            RegistrationField {
                name: "verification_token",
                label: "Verification Token",
                storage: "lark_verification_token_encrypted",
                secret: true,
                required: true,
                patchable: true,
                clearable: false,
                webhook_secret: true,
                hint: Some("Event Subscriptions > Security in the Lark/Feishu console."),
                platform_fallback: None,
            },
            RegistrationField {
                name: "app_id",
                label: "App ID",
                storage: "app_id",
                secret: false,
                required: true,
                patchable: true,
                clearable: false,
                webhook_secret: false,
                hint: None,
                platform_fallback: None,
            },
            RegistrationField {
                name: "app_secret",
                label: "App Secret",
                storage: "app_secret_encrypted",
                secret: true,
                required: true,
                patchable: true,
                clearable: false,
                webhook_secret: false,
                hint: None,
                platform_fallback: None,
            },
            RegistrationField {
                name: "encrypt_key",
                label: "Encrypt Key",
                storage: "lark_encrypt_key_encrypted",
                secret: true,
                required: false,
                patchable: true,
                clearable: true,
                webhook_secret: true,
                hint: Some(
                    "Optional. Required only when encrypted callbacks are enabled in the platform console.",
                ),
                platform_fallback: None,
            },
        ],
        extra_fields: &[
            // Older clients submit a dummy token alongside the app credentials.
            RegistrationField {
                required: false,
                ..BOT_TOKEN_FIELD
            },
            RegistrationField {
                name: "public_key",
                label: "Public Key",
                storage: "public_key",
                secret: false,
                required: false,
                patchable: false,
                clearable: false,
                webhook_secret: false,
                hint: None,
                platform_fallback: None,
            },
        ],
        setup_instructions: &[
            "In Lark/Feishu Event Subscriptions, copy the Verification Token from Security settings. Encrypt Key is optional and should match the Encrypt Key field from the same panel if you enabled encrypted callbacks.",
        ],
        ..RegistrationDescriptor::default()
    }
}

pub(crate) fn parse_lark_bot_credentials(bot_token: &str) -> AppResult<(&str, &str)> {
    bot_token
        .split_once(':')
        .ok_or_else(|| AppError::Internal("stored Lark/Feishu bot token is malformed".to_string()))
}

pub(crate) fn updated_lark_token(
    current: &str,
    fields: &super::super::channel_platform::RegistrationValues<'_>,
) -> AppResult<Option<zeroize::Zeroizing<String>>> {
    if fields.get("app_id").is_none() && fields.get("app_secret").is_none() {
        return Ok(None);
    }
    let (app_id, app_secret) = parse_lark_bot_credentials(current)?;
    Ok(Some(zeroize::Zeroizing::new(format!(
        "{}:{}",
        fields.get("app_id").unwrap_or(app_id),
        fields.get("app_secret").unwrap_or(app_secret)
    ))))
}

#[cfg(test)]
impl LarkFamilyAdapter {
    pub(crate) fn media_test_adapter(base: &str, platform: &str) -> Self {
        Self {
            base_url: base.into(),
            platform: platform.into(),
            token_exchange_cache: Arc::new(TokenExchangeCache::new()),
        }
    }
}

#[async_trait::async_trait]
impl PlatformAdapter for LarkFamilyAdapter {
    async fn resolve_thread(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        facts: &crate::models::channel_thread::ChannelThreadFacts,
        ancestors: &[crate::models::channel_thread::ChannelThreadFacts],
    ) -> AppResult<Option<crate::models::channel_thread::ChannelThreadFacts>> {
        self.resolve_native_thread(http, credentials, facts, ancestors)
            .await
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
    fn thread_capabilities(&self) -> crate::services::channel_platform::ThreadCapabilities {
        crate::services::channel_platform::ThreadCapabilities {
            thread_reply: true,
            thread_history: true,
            thread_follow: true,
            ..Default::default()
        }
    }

    fn thread_facts(
        &self,
        inbound: &InboundMessage,
        _bot: &ChannelBot,
        bot_user_id: Option<&str>,
    ) -> Option<crate::models::channel_thread::ChannelThreadFacts> {
        super::thread_facts::lark(inbound, bot_user_id)
    }

    fn display_name(&self) -> &str {
        if self.platform == "feishu" {
            "Feishu"
        } else {
            "Lark"
        }
    }
    fn media_capabilities(&self) -> MediaCapabilities {
        MediaCapabilities::ALL
    }
    fn outbound_capabilities(&self) -> crate::services::channel_platform::OutboundCapabilities {
        crate::services::channel_platform::OutboundCapabilities {
            initiated_send: true,
            reply_to: false,
            thread: false,
            edit: true,
        }
    }

    fn supports_verified_forwarding(&self) -> bool {
        true
    }

    fn inbound_identity<'a>(
        &self,
        event: &'a str,
        _activity: Option<&str>,
    ) -> Option<(&'static str, &'a str)> {
        (!event.is_empty() && event.len() <= 512).then_some(("lark-inbound", event))
    }

    fn platform_id(&self) -> &str {
        &self.platform
    }

    fn registration(&self) -> super::super::channel_platform::RegistrationDescriptor {
        super::super::channel_platform::RegistrationDescriptor {
            documentation_url: Some(if self.platform == "feishu" {
                "https://open.feishu.cn/document/server-docs/event-subscription-guide/event-subscription-configure-/request-url-configuration-case"
            } else {
                "https://open.larksuite.com/document/server-docs/event-subscription-guide/event-subscription-configure-/request-url-configuration-case"
            }),
            ..lark_registration()
        }
    }

    fn updated_token_error(&self, error: AppError) -> AppError {
        AppError::ValidationError(format!(
            "invalid {} app credentials: {error}",
            self.platform_id()
        ))
    }

    fn records_verification_result(&self) -> bool {
        true
    }

    fn validate_stored_verification(&self, bot: &ChannelBot) -> AppResult<()> {
        if bot.lark_verification_token_encrypted.is_none() {
            return Err(AppError::ValidationError(format!(
                "Lark/Feishu bot is missing Verification Token. PATCH /api/v1/channel-bots/{} with verification_token before verify.",
                bot.id
            )));
        }
        Ok(())
    }

    fn registration_token(
        &self,
        fields: &super::super::channel_platform::RegistrationValues<'_>,
    ) -> AppResult<zeroize::Zeroizing<String>> {
        Ok(zeroize::Zeroizing::new(
            match (fields.get("app_id"), fields.get("app_secret")) {
                (Some(id), Some(secret)) => format!("{id}:{secret}"),
                _ => fields.get("bot_token").unwrap_or_default().to_string(),
            },
        ))
    }

    fn updated_token(
        &self,
        current: &str,
        fields: &super::super::channel_platform::RegistrationValues<'_>,
    ) -> AppResult<Option<zeroize::Zeroizing<String>>> {
        updated_lark_token(current, fields)
    }

    fn supports_reply_metadata(&self, metadata: &serde_json::Value) -> bool {
        metadata.get("card").is_some()
    }

    async fn prepare_webhook(
        &self,
        bot: &ChannelBot,
        secrets: Option<&PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> AppResult<PreparedWebhook> {
        self.prepare_lark_webhook(bot, secrets, headers, body)
    }

    async fn verify_webhook(
        &self,
        bot: &ChannelBot,
        secrets: Option<&PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> AppResult<()> {
        self.prepare_lark_webhook(bot, secrets, headers, body)
            .map(|_| ())
    }

    async fn parse_inbound(&self, body: &[u8]) -> AppResult<Vec<InboundMessage>> {
        let payload: serde_json::Value = serde_json::from_slice(body)
            .map_err(|e| AppError::BadRequest(format!("invalid Lark/Feishu webhook JSON: {e}")))?;

        // `url_verification` is answered during webhook preparation after the
        // bot lookup + verification-token check. Be defensive if it still
        // reaches parsing.
        if payload.get("type").and_then(|v| v.as_str()) == Some("url_verification") {
            return Ok(Vec::new());
        }

        // Lark Event API v2 wraps the event data in an `event` field
        let event = match payload.get("event") {
            Some(e) => e,
            None => return Ok(Vec::new()),
        };

        let header = match payload.get("header") {
            Some(h) => h,
            None => return Ok(Vec::new()),
        };

        let event_type = header.get("event_type").and_then(|v| v.as_str());

        let parsed = match event_type {
            Some("im.message.receive_v1") => {
                parse_message_event(&self.base_url, event, payload.clone())
            }
            Some("card.action.trigger") => parse_card_action_event(header, event, payload.clone()),
            _ => None,
        };

        match parsed {
            Some(msg) => Ok(vec![msg]),
            None => Ok(Vec::new()),
        }
    }

    async fn bot_user_id(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
    ) -> AppResult<Option<String>> {
        let Some((app_id, app_secret)) = credentials.token.split_once(':') else {
            return Ok(None);
        };
        let token = self
            .get_tenant_access_token(http, app_id, app_secret)
            .await?;
        let response = media::response_json(
            http.get(format!("{}/open-apis/bot/v3/info", self.base_url))
                .bearer_auth(token.as_str()),
        )
        .await?;
        Ok(response["bot"]["open_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
            .map(str::to_owned))
    }

    async fn chat_title(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
    ) -> AppResult<Option<String>> {
        if conversation_id.is_empty()
            || conversation_id.len() > 128
            || !conversation_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Ok(None);
        }
        let Some((app_id, app_secret)) = credentials.token.split_once(':') else {
            return Ok(None);
        };
        let token = self
            .get_tenant_access_token(http, app_id, app_secret)
            .await?;
        let response = media::response_json(
            http.get(format!(
                "{}/open-apis/im/v1/chats/{conversation_id}",
                self.base_url
            ))
            .bearer_auth(token.as_str()),
        )
        .await?;
        Ok(response["data"]["name"].as_str().map(str::to_owned))
    }

    async fn fetch_attachment(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        attachment: &InboundAttachment,
        max_bytes: u64,
    ) -> AppResult<FetchedMedia> {
        let base = url::Url::parse(&self.base_url).map_err(|_| media::fetch_failed())?;
        let host = base.host_str().ok_or_else(media::fetch_failed)?;
        // Validate before token acquisition, and again on the actual byte request.
        media::media_client(&attachment.url, Some(&[host]), Some(&self.base_url)).await?;
        let (app_id, app_secret) = credentials
            .token
            .split_once(':')
            .ok_or_else(media::fetch_failed)?;
        let token = self
            .get_tenant_access_token(http, app_id, app_secret)
            .await?;
        let response = media::download_response(
            &attachment.url,
            &[host],
            Some(&self.base_url),
            Some(&token),
            attachment,
            max_bytes,
        )
        .await?;
        let provider_name = filename::from_headers(response.headers());
        let mut fetched = media::bounded_response(response, max_bytes).await?;
        let maximum = crate::services::assistant_upload_service::MAX_FILENAME_CHARS
            .min(media::MAX_FILENAME_CHARS);
        fetched.filename = crate::services::attachment_filename::original_name(
            attachment.filename.as_deref(),
            maximum,
        )
        .or(provider_name);
        fetched.mime_type = fetched.mime_type.or_else(|| attachment.mime_type.clone());
        Ok(fetched)
    }

    async fn send_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        if !reply.attachments.is_empty() {
            if reply.text.as_deref().is_some_and(|s| !s.is_empty())
                || reply
                    .metadata
                    .as_ref()
                    .is_some_and(|m| self.supports_reply_metadata(m))
            {
                let mut text = reply.clone();
                text.attachments.clear();
                self.send_reply(http, credentials, conversation_id, &text)
                    .await?;
            }
            let (app_id, app_secret) = credentials
                .token
                .split_once(':')
                .ok_or_else(media::upload_failed)?;
            let token = self
                .get_tenant_access_token(http, app_id, app_secret)
                .await?;
            let mut last = None;
            for attachment in &reply.attachments {
                if let Some(caption) = &attachment.caption {
                    let text = OutboundReply {
                        attachments: vec![],
                        text: Some(caption.clone()),
                        metadata: None,
                        reply_to_platform_message_id: None,
                    };
                    self.send_reply(http, credentials, conversation_id, &text)
                        .await?;
                }
                let image = attachment.kind == MediaKind::Image;
                let (endpoint, field, key) = if image {
                    ("images", "image", "image_key")
                } else {
                    ("files", "file", "file_key")
                };
                let mut form =
                    reqwest::multipart::Form::new().part(field, media::multipart_part(attachment)?);
                if image {
                    form = form.text("image_type", "message");
                } else {
                    form = form.text("file_type", "stream").text(
                        "file_name",
                        media::safe_filename(attachment.filename.as_deref()),
                    );
                }
                let upload = media::platform_json(
                    http.post(format!("{}/open-apis/im/v1/{endpoint}", self.base_url))
                        .bearer_auth(token.as_str())
                        .multipart(form),
                    self.display_name(),
                    &[],
                )
                .await?;
                let code = upload["code"].as_i64().ok_or_else(media::upload_failed)?;
                if code != 0 {
                    return Err(
                        crate::services::channel_platform::classify_upstream_refusal(
                            self.display_name(),
                            &format!(
                                "code {code}: {}",
                                upload["msg"].as_str().unwrap_or("provider refusal")
                            ),
                            &[],
                        ),
                    );
                }
                let handle = upload["data"][key]
                    .as_str()
                    .ok_or_else(media::upload_failed)?;
                let content = serde_json::json!({key: handle}).to_string();
                let response = media::platform_json(http.post(format!("{}/open-apis/im/v1/messages", self.base_url))
                    .query(&[("receive_id_type", "chat_id")]).bearer_auth(token.as_str())
                    .json(&serde_json::json!({"receive_id": conversation_id, "msg_type": field, "content": content})), self.display_name(), &[]).await?;
                let code = response["code"].as_i64().ok_or_else(media::upload_failed)?;
                if code != 0 {
                    return Err(
                        crate::services::channel_platform::classify_upstream_refusal(
                            self.display_name(),
                            &format!(
                                "code {code}: {}",
                                response["msg"].as_str().unwrap_or("provider refusal")
                            ),
                            &[],
                        ),
                    );
                }
                last = Some(
                    response["data"]["message_id"]
                        .as_str()
                        .ok_or_else(media::upload_failed)?
                        .to_string(),
                );
            }
            return Ok(last);
        }
        let bot_token = credentials.token;
        // For Lark/Feishu, bot_token is stored as "app_id:app_secret".
        // We must exchange it for a tenant_access_token first.
        let (app_id, app_secret) = bot_token.split_once(':').ok_or_else(|| {
            AppError::ChannelPlatformError(format!(
                "{} bot_token must be in app_id:app_secret format",
                self.platform
            ))
        })?;

        let tenant_token = self
            .get_tenant_access_token(http, app_id, app_secret)
            .await?;

        let body = build_addressed_message_body(conversation_id, reply);

        let url = format!(
            "{}/open-apis/im/v1/messages?receive_id_type=chat_id",
            self.base_url
        );

        crate::services::channel_platform::mark_provider_attempt().await?;
        let response = http
            .post(&url)
            .bearer_auth(tenant_token.as_str())
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "{} send message request failed: {}",
                    self.platform,
                    e.without_url()
                ))
            })?;
        let status = response.status();
        super::workspace_response(status)?;
        let retry_after = super::retry_after(&response);
        if super::workspace_post() && status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(AppError::RateLimitedWithRetry { retry_after });
        }
        let resp: serde_json::Value = response.json().await.map_err(|e| {
            AppError::ChannelPlatformError(format!(
                "{} send message response parse failed: {}",
                self.platform,
                e.without_url()
            ))
        })?;

        // Lark success: { "code": 0, "data": { "message_id": "..." } }
        let code = resp.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if super::workspace_post() {
            match code {
                230020 | 99991400 => return Err(AppError::RateLimitedWithRetry { retry_after }),
                0 | 230002 => {}
                _ => return Err(crate::services::channel_text_delivery::unconfirmed()),
            }
        }
        if code != 0 {
            let msg = resp
                .get("msg")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            // 230002 is the documented bot-outside-group refusal. Other
            // non-zero codes require an explicit chat-membership marker.
            let description = if code == 230002 {
                "bot can not be outside the group"
            } else {
                msg
            };
            return Err(
                crate::services::channel_platform::classify_upstream_refusal(
                    &self.platform,
                    description,
                    UNREACHABLE_TARGET_MARKERS,
                ),
            );
        }

        let message_id = resp
            .get("data")
            .and_then(|d| d.get("message_id"))
            .and_then(|v| v.as_str())
            .map(String::from);

        Ok(message_id)
    }

    async fn edit_reply(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
        _conversation_id: &str,
        platform_message_id: &str,
        edit: &OutboundEdit,
    ) -> AppResult<()> {
        let bot_token = credentials.token;
        let (app_id, app_secret) = bot_token.split_once(':').ok_or_else(|| {
            AppError::ChannelPlatformError(format!(
                "{} bot_token must be in app_id:app_secret format",
                self.platform
            ))
        })?;

        let tenant_token = self
            .get_tenant_access_token(http, app_id, app_secret)
            .await?;

        let (method, body) = build_edit_request(edit);
        let url = format!(
            "{}/open-apis/im/v1/messages/{}",
            self.base_url, platform_message_id
        );

        let request = match method {
            reqwest::Method::PATCH => http.patch(&url),
            _ => http.put(&url),
        };

        let resp: serde_json::Value = request
            .bearer_auth(tenant_token.as_str())
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "{} edit message request failed: {e}",
                    self.platform
                ))
            })?
            .json()
            .await
            .map_err(|e| {
                AppError::ChannelPlatformError(format!(
                    "{} edit message response parse failed: {e}",
                    self.platform
                ))
            })?;

        let code = resp.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if code == 0 {
            return Ok(());
        }

        let msg = resp
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");

        Err(classify_edit_error(&self.platform, code, msg))
    }

    async fn register_webhook(
        &self,
        _http: &reqwest::Client,
        _bot_token: &str,
        _webhook_url: &str,
        _secret: &str,
    ) -> AppResult<()> {
        // Lark/Feishu webhook URLs are configured in the Developer Console,
        // not via API. This is a no-op.
        Ok(())
    }

    async fn verify_bot_token(
        &self,
        http: &reqwest::Client,
        credentials: &crate::services::channel_platform::BotCredentials<'_>,
    ) -> AppResult<BotIdentity> {
        let bot_token = credentials.token;
        // For Lark/Feishu, bot_token is "app_id:app_secret". Verify the
        // credentials by attempting to obtain a tenant_access_token.
        let (app_id, app_secret) = bot_token.split_once(':').ok_or_else(|| {
            AppError::ChannelPlatformError(format!(
                "{} bot_token must be in app_id:app_secret format (provide both app_id and app_secret)",
                self.platform
            ))
        })?;

        // Registration classifies HTTP rejections before parsing; runtime
        // token exchange callers keep their existing error contract and cache.
        let _token = self
            .get_tenant_access_token_for(http, app_id, app_secret, true)
            .await?;

        Ok(BotIdentity {
            platform_bot_id: app_id.to_string(),
            display_name: None,
            platform_bot_username: format!("{}_bot", self.platform),
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod known_answers;
#[cfg(test)]
mod tests {
    use super::*;
    use cbc::cipher::{BlockModeEncrypt, block_padding::Pkcs7};

    #[tokio::test]
    async fn token_verification_classifies_http_rejections_before_json() {
        for platform in ["lark", "feishu"] {
            let server = wiremock::MockServer::start().await;
            let adapter = LarkFamilyAdapter::media_test_adapter(&server.uri(), platform);
            super::super::assert_token_verification_statuses(
                &adapter,
                &server,
                "app:private-token",
                &format!("{platform} credential verification"),
            )
            .await;
        }
    }
    type Aes256CbcEnc = cbc::Encryptor<Aes256>;

    /// Tests only exercise parsing/signature verification paths, so they
    /// never actually hit the cache. We still need a concrete instance to
    /// pass to the adapter constructors.
    fn test_cache() -> Arc<TokenExchangeCache> {
        Arc::new(TokenExchangeCache::new())
    }

    #[tokio::test]
    async fn registration_verifies_app_credentials_without_a_bot_token() {
        use crate::services::channel_platform::{BotCredentials, RegistrationValues};
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for platform in ["lark", "feishu"] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/open-apis/auth/v3/tenant_access_token/internal"))
                .and(body_json(serde_json::json!({
                    "app_id": "cli_test", "app_secret": "app-secret"
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0, "tenant_access_token": "tenant-token", "expire": 7200
                })))
                .expect(1)
                .mount(&server)
                .await;
            let adapter = LarkFamilyAdapter::media_test_adapter(&server.uri(), platform);
            let descriptor = adapter.registration();
            assert!(
                !descriptor
                    .fields
                    .iter()
                    .any(|field| field.name == "bot_token")
            );
            let mut fields = RegistrationValues(std::collections::BTreeMap::from([
                ("app_id", "cli_test"),
                ("app_secret", "app-secret"),
                ("verification_token", "verification-token"),
            ]));
            descriptor.validate(&fields, false).unwrap();
            let token = adapter.registration_token(&fields).unwrap();
            let identity = adapter
                .verify_bot_token(
                    &reqwest::Client::new(),
                    &BotCredentials::from(token.as_str()),
                )
                .await
                .unwrap();
            assert_eq!(identity.platform_bot_id, "cli_test");

            // Old clients can still submit the redundant field without changing credentials.
            fields.0.insert("bot_token", "legacy-placeholder");
            descriptor.validate(&fields, false).unwrap();
            assert_eq!(*adapter.registration_token(&fields).unwrap(), *token);
        }
    }

    #[test]
    fn registration_requires_app_and_webhook_credentials_even_with_a_legacy_token() {
        use crate::services::channel_platform::RegistrationValues;

        for adapter in [
            LarkFamilyAdapter::lark(test_cache()),
            LarkFamilyAdapter::feishu(test_cache()),
        ] {
            let descriptor = adapter.registration();
            for missing in ["app_id", "app_secret", "verification_token"] {
                let mut fields = RegistrationValues(std::collections::BTreeMap::from([
                    ("bot_token", "legacy-placeholder"),
                    ("app_id", "cli_test"),
                    ("app_secret", "app-secret"),
                    ("verification_token", "verification-token"),
                ]));
                fields.0.remove(missing);
                assert!(descriptor.validate(&fields, false).is_err(), "{missing}");
                fields.0.insert(missing, " ");
                assert!(descriptor.validate(&fields, false).is_err(), "{missing}");
            }
        }
    }

    #[test]
    fn build_edit_request_uses_patch_for_cards() {
        let edit = OutboundEdit {
            text: None,
            metadata: Some(serde_json::json!({
                "card": {
                    "config": { "update_multi": true },
                    "header": { "title": { "tag": "plain_text", "content": "Streaming" } }
                }
            })),
        };

        let (method, body) = build_edit_request(&edit);
        assert_eq!(method, reqwest::Method::PATCH);
        assert!(body.get("content").and_then(|v| v.as_str()).is_some());
        assert!(body.get("msg_type").is_none());
    }

    #[test]
    fn build_edit_request_uses_put_for_text() {
        let edit = OutboundEdit {
            text: Some("hello".to_string()),
            metadata: None,
        };

        let (method, body) = build_edit_request(&edit);
        assert_eq!(method, reqwest::Method::PUT);
        assert_eq!(body.get("msg_type").and_then(|v| v.as_str()), Some("text"));
        assert_eq!(
            body.get("content").and_then(|v| v.as_str()),
            Some("{\"text\":\"hello\"}")
        );
    }

    fn make_test_bot(platform: &str) -> ChannelBot {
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
            platform: platform.to_string(),
            label: "Test Lark Bot".to_string(),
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
            platform_bot_id: "cli_test".to_string(),
            platform_bot_username: "testbot".to_string(),
            webhook_registered: true,
            webhook_secret_hash: "unused_for_lark".to_string(),
            app_id: Some("cli_test".to_string()),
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

    fn make_lark_secrets(
        verification_token: Option<&str>,
        encrypt_key: Option<&str>,
    ) -> PlatformVerifySecrets {
        let mut secrets = PlatformVerifySecrets::default();
        if let Some(token) = verification_token {
            secrets.insert("verification_token", token.to_string());
        }
        if let Some(key) = encrypt_key {
            secrets.insert("encrypt_key", key.to_string());
        }
        secrets
    }

    fn message_event_body(token: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_123",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000000",
                "token": token
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_user123",
                        "name": "Alice"
                    }
                },
                "message": {
                    "message_id": "om_msg456",
                    "chat_id": "oc_chat789",
                    "chat_type": "p2p",
                    "message_type": "text",
                    "content": "{\"text\":\"Hello bot\"}"
                }
            }
        }))
        .unwrap()
    }

    fn challenge_body(token: &str, challenge: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "type": "url_verification",
            "challenge": challenge,
            "token": token
        }))
        .unwrap()
    }

    fn sign_request(timestamp: &str, nonce: &str, encrypt_key: &str, body: &[u8]) -> String {
        let mut signed =
            Vec::with_capacity(timestamp.len() + nonce.len() + encrypt_key.len() + body.len());
        signed.extend_from_slice(timestamp.as_bytes());
        signed.extend_from_slice(nonce.as_bytes());
        signed.extend_from_slice(encrypt_key.as_bytes());
        signed.extend_from_slice(body);
        hex::encode(Sha256::digest(&signed))
    }

    // Reproducible encrypted fixture recipe:
    // let iv = [0u8, 1, 2, ..., 15];
    // let key = sha256(encrypt_key);
    // body = base64(iv || aes256_cbc_pkcs7_encrypt(key, iv, plaintext_json)).
    fn encrypt_payload(encrypt_key: &str, plaintext: &[u8]) -> String {
        let iv: [u8; 16] = std::array::from_fn(|idx| idx as u8);
        let key = Sha256::digest(encrypt_key.as_bytes());
        let mut buffer = plaintext.to_vec();
        let block_size = 16;
        let pad_len = block_size - (buffer.len() % block_size);
        buffer.resize(buffer.len() + pad_len, 0);
        let ciphertext = Aes256CbcEnc::new(&key, (&iv).into())
            .encrypt_padded::<Pkcs7>(&mut buffer, plaintext.len())
            .unwrap()
            .to_vec();

        let mut combined = iv.to_vec();
        combined.extend_from_slice(&ciphertext);
        base64::engine::general_purpose::STANDARD.encode(combined)
    }

    fn encrypted_request_body(encrypt_key: &str, plaintext: &[u8]) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "encrypt": encrypt_payload(encrypt_key, plaintext)
        }))
        .unwrap()
    }

    fn signed_headers(
        timestamp: &str,
        nonce: &str,
        signature: Option<&str>,
    ) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-lark-request-timestamp", timestamp.parse().unwrap());
        headers.insert("x-lark-request-nonce", nonce.parse().unwrap());
        if let Some(signature) = signature {
            headers.insert("x-lark-signature", signature.parse().unwrap());
        }
        headers
    }

    // -- platform_id ---------------------------------------------------------

    #[test]
    fn platform_id_lark() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        assert_eq!(adapter.platform_id(), "lark");
    }

    #[test]
    fn platform_id_feishu() {
        let adapter = LarkFamilyAdapter::feishu(test_cache());
        assert_eq!(adapter.platform_id(), "feishu");
    }

    // -- verification / preprocessing ---------------------------------------

    #[tokio::test]
    async fn verify_webhook_plaintext_without_encrypt_key_accepts_correct_token() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let headers = axum::http::HeaderMap::new();
        let body = message_event_body("verify_token");
        let secrets = make_lark_secrets(Some("verify_token"), None);

        adapter
            .verify_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect("plaintext token verification should pass");
    }

    #[tokio::test]
    async fn verify_webhook_plaintext_without_encrypt_key_rejects_wrong_token() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let headers = axum::http::HeaderMap::new();
        let body = message_event_body("wrong_token");
        let secrets = make_lark_secrets(Some("verify_token"), None);

        let err = adapter
            .verify_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect_err("wrong token should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
        assert!(err.to_string().contains("verification token mismatch"));
    }

    #[tokio::test]
    async fn prepare_webhook_encrypted_body_returns_decrypted_bytes() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let timestamp = "1710000000";
        let nonce = "nonce-123";
        let encrypt_key = "test-encrypt-key";
        let plaintext = message_event_body("verify_token");
        let body = encrypted_request_body(encrypt_key, &plaintext);
        let signature = sign_request(timestamp, nonce, encrypt_key, &body);
        let headers = signed_headers(timestamp, nonce, Some(&signature));
        let secrets = make_lark_secrets(Some("verify_token"), Some(encrypt_key));

        let prepared = adapter
            .prepare_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect("encrypted payload should verify and decrypt");

        assert_eq!(prepared.body, plaintext);
        assert!(prepared.challenge_response.is_none());
    }

    #[tokio::test]
    async fn verify_webhook_encrypted_body_rejects_wrong_decrypted_token() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let timestamp = "1710000000";
        let nonce = "nonce-123";
        let encrypt_key = "test-encrypt-key";
        let plaintext = message_event_body("wrong_token");
        let body = encrypted_request_body(encrypt_key, &plaintext);
        let signature = sign_request(timestamp, nonce, encrypt_key, &body);
        let headers = signed_headers(timestamp, nonce, Some(&signature));
        let secrets = make_lark_secrets(Some("verify_token"), Some(encrypt_key));

        let err = adapter
            .verify_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect_err("wrong decrypted token should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    #[tokio::test]
    async fn verify_webhook_encrypted_body_rejects_invalid_signature() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let encrypt_key = "test-encrypt-key";
        let plaintext = message_event_body("verify_token");
        let body = encrypted_request_body(encrypt_key, &plaintext);
        let headers = signed_headers("1710000000", "nonce-123", Some("deadbeef"));
        let secrets = make_lark_secrets(Some("verify_token"), Some(encrypt_key));

        let err = adapter
            .verify_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect_err("bad signature should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
        assert!(err.to_string().contains("signature verification failed"));
    }

    #[tokio::test]
    async fn verify_webhook_rejects_plaintext_when_encrypt_key_is_configured() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let body = message_event_body("verify_token");
        let secrets = make_lark_secrets(Some("verify_token"), Some("test-encrypt-key"));

        let err = adapter
            .verify_webhook(&bot, Some(&secrets), &axum::http::HeaderMap::new(), &body)
            .await
            .expect_err("plaintext should be rejected when encrypt_key is configured");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
        assert!(err.to_string().contains("payload was plaintext"));
    }

    #[tokio::test]
    async fn prepare_webhook_plaintext_challenge_returns_challenge_response() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let body = challenge_body("verify_token", "abc123def456");
        let secrets = make_lark_secrets(Some("verify_token"), None);

        let prepared = adapter
            .prepare_webhook(&bot, Some(&secrets), &axum::http::HeaderMap::new(), &body)
            .await
            .expect("challenge should be accepted");

        assert_eq!(
            prepared.challenge_response,
            Some(serde_json::json!({ "challenge": "abc123def456" }))
        );
    }

    #[tokio::test]
    async fn prepare_webhook_plaintext_challenge_rejects_wrong_token() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let body = challenge_body("wrong_token", "abc123def456");
        let secrets = make_lark_secrets(Some("verify_token"), None);

        let err = adapter
            .prepare_webhook(&bot, Some(&secrets), &axum::http::HeaderMap::new(), &body)
            .await
            .expect_err("wrong challenge token should fail");
        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
    }

    #[tokio::test]
    async fn prepare_webhook_encrypted_challenge_returns_challenge_response() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let timestamp = "1710000000";
        let nonce = "challenge-nonce";
        let encrypt_key = "test-encrypt-key";
        let plaintext = challenge_body("verify_token", "encrypted-challenge");
        let body = encrypted_request_body(encrypt_key, &plaintext);
        let signature = sign_request(timestamp, nonce, encrypt_key, &body);
        let headers = signed_headers(timestamp, nonce, Some(&signature));
        let secrets = make_lark_secrets(Some("verify_token"), Some(encrypt_key));

        let prepared = adapter
            .prepare_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect("encrypted challenge should be accepted");

        assert_eq!(
            prepared.challenge_response,
            Some(serde_json::json!({ "challenge": "encrypted-challenge" }))
        );
    }

    #[tokio::test]
    async fn prepare_webhook_encrypted_challenge_rejects_invalid_signature_before_decrypt() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let bot = make_test_bot("lark");
        let encrypt_key = "test-encrypt-key";
        let plaintext = challenge_body("verify_token", "encrypted-challenge");
        let body = encrypted_request_body(encrypt_key, &plaintext);
        let headers = signed_headers("1710000000", "challenge-nonce", Some("deadbeef"));
        let secrets = make_lark_secrets(Some("verify_token"), Some(encrypt_key));

        let err = adapter
            .prepare_webhook(&bot, Some(&secrets), &headers, &body)
            .await
            .expect_err("invalid signature should fail before decrypt");

        assert!(matches!(err, AppError::ChannelWebhookVerificationFailed(_)));
        assert!(err.to_string().contains("signature verification failed"));
    }

    // -- parse_inbound -------------------------------------------------------

    #[tokio::test]
    async fn parse_text_message() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_123",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000000",
                "nonce": "abc123"
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_user123",
                        "name": "Alice"
                    }
                },
                "message": {
                    "message_id": "om_msg456",
                    "chat_id": "oc_chat789",
                    "chat_type": "p2p",
                    "message_type": "text",
                    "content": "{\"text\":\"Hello bot\"}"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.platform_message_id, "om_msg456");
        assert_eq!(m.conversation_id, "oc_chat789");
        assert_eq!(m.conversation_type, "private");
        assert_eq!(m.sender_platform_id, "ou_user123");
        assert_eq!(m.sender_display_name.as_deref(), Some("Alice"));
        assert_eq!(m.content_type, "text");
        assert_eq!(m.text.as_deref(), Some("Hello bot"));
    }

    #[tokio::test]
    async fn parse_group_message() {
        let adapter = LarkFamilyAdapter::feishu(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_group",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000001"
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_bob"
                    }
                },
                "message": {
                    "message_id": "om_grp",
                    "chat_id": "oc_grp",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": "{\"text\":\"Group message\"}"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].conversation_type, "group");
    }

    #[tokio::test]
    async fn parse_image_message_preserves_image_key_attachment() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_img",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000002"
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_image_user",
                        "name": "Image Sender"
                    }
                },
                "message": {
                    "message_id": "om_image_msg",
                    "chat_id": "oc_image_chat",
                    "chat_type": "p2p",
                    "message_type": "image",
                    "content": "{\"image_key\":\"img_v3_abcdef\"}"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let message = &msgs[0];
        assert_eq!(message.content_type, "image");
        assert!(message.text.is_none());
        assert_eq!(message.attachments.len(), 1);
        let attachment = &message.attachments[0];
        assert_eq!(attachment.content_type, "image");
        assert_eq!(
            attachment.platform_message_id.as_deref(),
            Some("om_image_msg")
        );
        assert_eq!(attachment.image_key.as_deref(), Some("img_v3_abcdef"));
        assert!(attachment.file_key.is_none());
        assert_eq!(
            attachment.url,
            "https://open.larksuite.com/open-apis/im/v1/messages/om_image_msg/resources/img_v3_abcdef?type=image"
        );
    }

    #[test]
    fn lark_native_image_and_file_selectors_keep_usable_original_names() {
        for kind in ["image", "file"] {
            for key in ["file_name", "name", "filename"] {
                if kind == "file" && key == "filename" {
                    continue;
                }
                for name in ["Receipt", "收据.JPG", "original.pdf"] {
                    let mut content = serde_json::json!({"image_key":"image", "file_key":"file"});
                    content[key] = serde_json::json!(name);
                    let items = extract_attachments(
                        "https://open.larksuite.com",
                        "message",
                        kind,
                        Some(&content),
                    );
                    assert_eq!(items[0].filename.as_deref(), Some(name));
                }
            }
            let content = serde_json::json!({"image_key":"image", "file_key":"file", "file_name":"bad\nname", "name":"valid.pdf"});
            assert_eq!(
                extract_attachments(
                    "https://open.larksuite.com",
                    "message",
                    kind,
                    Some(&content)
                )[0]
                .filename
                .as_deref(),
                Some(if kind == "image" {
                    "valid.pdf"
                } else {
                    "bad\nname"
                })
            );
        }
        let content =
            serde_json::json!({"file_key":"file", "file_name":"Director's © receipt (final).PDF"});
        assert_eq!(
            extract_attachments(
                "https://open.larksuite.com",
                "message",
                "file",
                Some(&content)
            )[0]
            .filename
            .as_deref(),
            Some("Director's © receipt (final).PDF")
        );
    }

    #[tokio::test]
    async fn parse_file_message_preserves_file_key_attachment() {
        let adapter = LarkFamilyAdapter::feishu(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_file",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000003"
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_file_user"
                    }
                },
                "message": {
                    "message_id": "om_file_msg",
                    "chat_id": "oc_file_chat",
                    "chat_type": "group",
                    "message_type": "file",
                    "content": "{\"file_key\":\"file_v3_abcdef\",\"file_name\":\"invoice.pdf\",\"file_size\":4096}"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let message = &msgs[0];
        assert_eq!(message.content_type, "file");
        assert_eq!(message.attachments.len(), 1);
        let attachment = &message.attachments[0];
        assert_eq!(attachment.content_type, "file");
        assert_eq!(
            attachment.platform_message_id.as_deref(),
            Some("om_file_msg")
        );
        assert_eq!(attachment.file_key.as_deref(), Some("file_v3_abcdef"));
        assert!(attachment.image_key.is_none());
        assert_eq!(attachment.filename.as_deref(), Some("invoice.pdf"));
        assert_eq!(attachment.size_bytes, Some(4096));
        assert_eq!(
            attachment.url,
            "https://open.feishu.cn/open-apis/im/v1/messages/om_file_msg/resources/file_v3_abcdef?type=file"
        );
    }

    #[tokio::test]
    async fn parse_url_verification_returns_empty() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "type": "url_verification",
            "challenge": "test_challenge",
            "token": "verify_token"
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_non_message_event_returns_empty() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_type": "im.chat.member.bot.added_v1"
            },
            "event": {
                "chat_id": "oc_xxx"
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_card_action_button_click() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_btn",
                "event_type": "card.action.trigger",
                "create_time": "1700000002"
            },
            "event": {
                "operator": {
                    "open_id": "ou_operator123",
                    "name": "Alice"
                },
                "action": {
                    "tag": "button",
                    "value": {
                        "button_id": "approve",
                        "step": 1
                    }
                },
                "context": {
                    "open_chat_id": "oc_chat123",
                    "chat_type": "p2p",
                    "open_message_id": "om_xxx"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.content_type, "card_action");
        assert_eq!(m.platform_message_id, "ev_btn");
        assert_eq!(m.reply_to_platform_message_id.as_deref(), Some("om_xxx"));

        let envelope: serde_json::Value = serde_json::from_str(m.text.as_deref().unwrap()).unwrap();
        assert_eq!(envelope["tag"], "button");
        assert_eq!(envelope["value"]["button_id"], "approve");
        assert_eq!(envelope["open_message_id"], "om_xxx");
    }

    #[tokio::test]
    async fn parse_card_action_form_submit() {
        let adapter = LarkFamilyAdapter::feishu(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_form",
                "event_type": "card.action.trigger"
            },
            "event": {
                "operator": {
                    "open_id": "ou_form_user"
                },
                "action": {
                    "tag": "form_submit",
                    "value": {
                        "submission": "confirm",
                        "source": "footer"
                    },
                    "form_value": {
                        "environment": "prod",
                        "reason": "deploy ready"
                    }
                },
                "context": {
                    "open_chat_id": "oc_form_chat",
                    "open_message_id": "om_form_msg"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        let envelope: serde_json::Value = serde_json::from_str(m.text.as_deref().unwrap()).unwrap();
        assert_eq!(envelope["tag"], "form_submit");
        assert_eq!(envelope["value"]["submission"], "confirm");
        assert_eq!(envelope["value"]["source"], "footer");
        assert_eq!(envelope["form_value"]["environment"], "prod");
        assert_eq!(envelope["form_value"]["reason"], "deploy ready");
        assert_eq!(
            m.raw_data["event"]["action"]["value"]["submission"],
            "confirm"
        );
        assert_eq!(
            m.raw_data["event"]["action"]["form_value"]["environment"],
            "prod"
        );
    }

    #[tokio::test]
    async fn parse_card_action_missing_chat_id_returns_empty() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_missing_chat",
                "event_type": "card.action.trigger"
            },
            "event": {
                "operator": {
                    "open_id": "ou_missing"
                },
                "action": {
                    "tag": "button"
                },
                "context": {
                    "open_message_id": "om_missing"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_no_event_field_returns_empty() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({ "schema": "2.0" });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();
        assert!(msgs.is_empty());
    }

    #[tokio::test]
    async fn parse_invalid_json_returns_error() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let result = adapter.parse_inbound(b"not json").await;
        assert!(result.is_err());
    }

    // -- conversation_type mapping -------------------------------------------

    #[test]
    fn conversation_type_mapping() {
        assert_eq!(map_conversation_type("p2p"), "private");
        assert_eq!(map_conversation_type("group"), "group");
        assert_eq!(map_conversation_type("unknown"), "group");
    }

    // -- content_type detection ----------------------------------------------

    #[test]
    fn content_type_detection() {
        assert_eq!(detect_content_type("text"), "text");
        assert_eq!(detect_content_type("image"), "image");
        assert_eq!(detect_content_type("file"), "file");
        assert_eq!(detect_content_type("audio"), "audio");
        assert_eq!(detect_content_type("video"), "video");
        assert_eq!(detect_content_type("interactive"), "text");
        assert_eq!(detect_content_type("sticker"), "unknown");
    }

    // -- text extraction -----------------------------------------------------

    #[test]
    fn extract_text_from_json_string() {
        assert_eq!(
            extract_text_content(r#"{"text":"Hello"}"#),
            Some("Hello".to_string())
        );
    }

    #[test]
    fn extract_text_missing_field() {
        assert_eq!(extract_text_content(r#"{"image_key":"abc"}"#), None);
    }

    #[test]
    fn extract_text_invalid_json() {
        assert_eq!(extract_text_content("not json"), None);
    }

    // -- base_url check ------------------------------------------------------

    #[test]
    fn lark_base_url() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        assert_eq!(adapter.base_url, "https://open.larksuite.com");
    }

    #[test]
    fn feishu_base_url() {
        let adapter = LarkFamilyAdapter::feishu(test_cache());
        assert_eq!(adapter.base_url, "https://open.feishu.cn");
    }

    // -- build_message_body --------------------------------------------------

    #[test]
    fn build_body_plain_text() {
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("hello".to_string()),
            reply_to_platform_message_id: None,
            metadata: None,
        };
        let (msg_type, content) = build_send_body(&reply);
        assert_eq!(msg_type, "text");
        assert_eq!(content, r#"{"text":"hello"}"#);
    }

    #[test]
    fn build_body_text_missing_defaults_to_empty() {
        let reply = OutboundReply {
            attachments: vec![],
            text: None,
            reply_to_platform_message_id: None,
            metadata: None,
        };
        let (msg_type, content) = build_send_body(&reply);
        assert_eq!(msg_type, "text");
        assert_eq!(content, r#"{"text":""}"#);
    }

    #[test]
    fn build_body_interactive_card() {
        let card = serde_json::json!({
            "config": { "update_multi": true },
            "header": {
                "title": { "tag": "plain_text", "content": "Agent Created" },
                "template": "green"
            },
            "elements": [
                { "tag": "markdown", "content": "Your agent is running!" }
            ]
        });
        let reply = OutboundReply {
            attachments: vec![],
            text: None,
            reply_to_platform_message_id: None,
            metadata: Some(serde_json::json!({ "card": card.clone() })),
        };
        let (msg_type, content) = build_send_body(&reply);
        assert_eq!(msg_type, "interactive");
        // Content is the card JSON serialized as a string
        let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed, card);
    }

    #[test]
    fn build_body_card_wins_over_text() {
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("ignored fallback".to_string()),
            reply_to_platform_message_id: None,
            metadata: Some(serde_json::json!({ "card": { "elements": [] } })),
        };
        let (msg_type, _) = build_send_body(&reply);
        assert_eq!(msg_type, "interactive");
    }

    #[test]
    fn build_body_metadata_without_card_uses_text() {
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("plain".to_string()),
            reply_to_platform_message_id: None,
            metadata: Some(serde_json::json!({ "other": "value" })),
        };
        let (msg_type, content) = build_send_body(&reply);
        assert_eq!(msg_type, "text");
        assert_eq!(content, r#"{"text":"plain"}"#);
    }

    // -- message with reply and thread ---------------------------------------

    #[tokio::test]
    async fn parse_message_with_reply_and_thread() {
        let adapter = LarkFamilyAdapter::lark(test_cache());
        let body = serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_type": "im.message.receive_v1"
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_reply_user"
                    }
                },
                "message": {
                    "message_id": "om_reply_msg",
                    "chat_id": "oc_chat",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": "{\"text\":\"reply text\"}",
                    "parent_id": "om_parent",
                    "thread_id": "ot_thread"
                }
            }
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = adapter.parse_inbound(&raw).await.unwrap();

        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.reply_to_platform_message_id.as_deref(), Some("om_parent"));
        assert_eq!(m.thread_id.as_deref(), Some("ot_thread"));
    }
    #[test]
    fn initiated_request_contains_only_target_and_content() {
        let mut reply = OutboundReply {
            attachments: vec![],
            text: Some("hello".into()),
            reply_to_platform_message_id: None,
            metadata: None,
        };
        let body = build_addressed_message_body("chat", &reply);
        assert_eq!(
            body,
            serde_json::json!({ "receive_id": "chat", "msg_type": "text", "content": "{\"text\":\"hello\"}" })
        );
        reply.reply_to_platform_message_id = Some("ignored".into());
        reply.metadata = Some(serde_json::json!({ "thread_id": "ignored" }));
        assert_eq!(build_addressed_message_body("chat", &reply), body);
    }

    #[tokio::test]
    async fn native_edit_capability_succeeds_on_platform_acceptance() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        for platform in ["lark", "feishu"] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).and(path("/open-apis/auth/v3/tenant_access_token/internal"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "code": 0, "tenant_access_token": "tenant-token", "expire": 7200 })))
                .mount(&server).await;
            Mock::given(method("PUT"))
                .and(path("/open-apis/im/v1/messages/message"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "code": 0 })),
                )
                .expect(1)
                .mount(&server)
                .await;
            let adapter = LarkFamilyAdapter {
                base_url: server.uri(),
                platform: platform.into(),
                token_exchange_cache: Arc::new(TokenExchangeCache::new()),
            };
            assert!(adapter.outbound_capabilities().edit);
            adapter
                .edit_reply(
                    &reqwest::Client::new(),
                    &"app:secret".into(),
                    "chat",
                    "message",
                    &OutboundEdit {
                        text: Some("updated".into()),
                        metadata: None,
                    },
                )
                .await
                .unwrap();
        }
    }

    #[test]
    fn upstream_target_refusals_are_classified_and_other_diagnostics_are_bounded() {
        for marker in UNREACHABLE_TARGET_MARKERS {
            let description = format!("{marker}: private message content");
            let error = crate::services::channel_platform::classify_upstream_refusal(
                "lark",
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
            "message content format incorrect".to_string(),
            "界".repeat(201),
        ] {
            let error = crate::services::channel_platform::classify_upstream_refusal(
                "lark",
                &description,
                UNREACHABLE_TARGET_MARKERS,
            );
            let expected: String = description.chars().take(200).collect();
            assert!(matches!(error, AppError::ChannelPlatformError(detail)
                if detail == format!("lark send failed: {expected}")));
        }
    }

    #[tokio::test]
    async fn send_classifies_membership_codes_and_messages_for_both_platforms() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let oversized = "界".repeat(201);
        for platform in ["lark", "feishu"] {
            for (code, description, unreachable) in [
                (230002, "private upstream detail", true),
                (
                    99999,
                    "bot is not in the chat: private upstream detail",
                    true,
                ),
                (99999, "message content format incorrect", false),
                (99999, oversized.as_str(), false),
            ] {
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .and(path("/open-apis/auth/v3/tenant_access_token/internal"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "code": 0, "tenant_access_token": "tenant-token", "expire": 7200
                    })))
                    .mount(&server)
                    .await;
                Mock::given(method("POST"))
                    .and(path("/open-apis/im/v1/messages"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "code": code, "msg": description
                    })))
                    .expect(1)
                    .mount(&server)
                    .await;
                let adapter = LarkFamilyAdapter {
                    base_url: server.uri(),
                    platform: platform.into(),
                    token_exchange_cache: Arc::new(TokenExchangeCache::new()),
                };
                let error = adapter
                    .send_reply(
                        &reqwest::Client::new(),
                        &crate::services::channel_platform::BotCredentials {
                            billing: None,
                            token: "app:secret",
                            platform_bot_id: None,
                            platform_secrets: None,
                        },
                        "chat",
                        &OutboundReply {
                            attachments: vec![],
                            text: Some("hello".into()),
                            reply_to_platform_message_id: None,
                            metadata: None,
                        },
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    matches!(error, AppError::ChannelConversationNotReachable(_)),
                    unreachable
                );
                if unreachable {
                    assert!(!error.to_string().contains("private upstream detail"));
                } else {
                    let expected: String = description.chars().take(200).collect();
                    assert!(matches!(error, AppError::ChannelPlatformError(detail)
                        if detail == format!("{platform} send failed: {expected}")));
                }
            }
        }
    }
}

#[cfg(test)]
mod callback_golden_tests {
    use super::*;
    use crate::services::{channel_platform::PlatformAdapter, channel_relay_service};

    #[tokio::test]
    async fn lark_feishu_callback_bytes_text_image_file_post_sticker_stay_identical() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/services/channel_adapters/fixtures/lark_callback");
        for platform in ["lark", "feishu"] {
            let adapter = LarkFamilyAdapter::media_test_adapter(
                if platform == "lark" {
                    "https://open.larksuite.com"
                } else {
                    "https://open.feishu.cn"
                },
                platform,
            );
            for kind in ["text", "image", "file", "post", "sticker"] {
                let bytes = std::fs::read(dir.join(format!("{platform}-{kind}-in.json"))).unwrap();
                let messages = adapter.parse_inbound(&bytes).await.unwrap();
                assert_eq!(messages.len(), 1);
                let inbound = &messages[0];
                let mut message = channel_relay_service::inbound_metadata(
                    "bot",
                    "route",
                    "owner",
                    platform,
                    inbound,
                    "route-key",
                    "relay-receipt",
                );
                message.created_at = "2026-10-19T00:00:00Z".parse().unwrap();
                let route = bson::from_document(bson::doc! {"_id":"route", "user_id":"owner", "channel_bot_id":"bot", "platform":platform, "platform_conversation_id":"*", "platform_conversation_type":"private", "agent_api_key_id":"route-key", "default_agent":true,"is_active":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).unwrap();
                let payload = channel_relay_service::build_callback_payload(
                    &message,
                    &route,
                    "route-key",
                    "route",
                    inbound,
                    None,
                    "https://nyxid.example",
                );
                let actual = serde_json::to_string(&payload).unwrap();
                let expected =
                    std::fs::read_to_string(dir.join(format!("{platform}-{kind}-golden.json")))
                        .unwrap();
                assert_eq!(actual, expected.trim_end(), "{platform} {kind}");
                if kind == "file" {
                    for (first, effective) in [
                        (serde_json::Value::Null, "Original receipt.pdf"),
                        (serde_json::json!("bad\rname"), "Original receipt.pdf"),
                        (serde_json::json!("x".repeat(1025)), "Original receipt.pdf"),
                        (
                            serde_json::json!("Director's © receipt (final).PDF"),
                            "Directors  receipt (final).PDF",
                        ),
                    ] {
                        let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                        let mut content: serde_json::Value = serde_json::from_str(
                            raw["event"]["message"]["content"].as_str().unwrap(),
                        )
                        .unwrap();
                        content["file_name"] = first.clone();
                        content["name"] = serde_json::json!("Original receipt.pdf");
                        raw["event"]["message"]["content"] = serde_json::json!(content.to_string());
                        let inbound = adapter
                            .parse_inbound(&serde_json::to_vec(&raw).unwrap())
                            .await
                            .unwrap()
                            .remove(0);
                        assert_eq!(inbound.attachments[0].filename.as_deref(), first.as_str());
                        let stored = channel_relay_service::inbound_metadata(
                            "bot",
                            "route",
                            "owner",
                            platform,
                            &inbound,
                            "route-key",
                            "relay-receipt",
                        );
                        let restored: crate::models::channel_message::ChannelMessage =
                            bson::from_document(bson::to_document(&stored).unwrap()).unwrap();
                        assert_eq!(restored.attachments[0].filename.as_deref(), first.as_str());
                        assert_eq!(
                            crate::services::channel_media_fetch::selector(&restored, 0, false)
                                .unwrap()
                                .filename
                                .as_deref(),
                            Some(effective)
                        );
                        let history = crate::handlers::channel_relay::message_to_item(
                            &restored,
                            "https://nyxid.example",
                        );
                        let history = serde_json::to_value(history).unwrap();
                        assert_eq!(
                            history["attachments"][0]["filename"].as_str(),
                            first.as_str()
                        );
                        assert!(history.get("effective_attachment_filenames").is_none());
                        let callback = channel_relay_service::build_callback_payload(
                            &restored,
                            &route,
                            "route-key",
                            "route",
                            &inbound,
                            None,
                            "https://nyxid.example",
                        );
                        assert_eq!(
                            callback.content.attachments[0].filename.as_deref(),
                            first.as_str()
                        );
                    }
                }
                if kind == "post" {
                    assert!(message.attachments.is_empty());
                    assert_eq!(message.embedded_attachments.len(), 1);
                    assert!(message.embedded_attachments[0].provider_ref.starts_with(
                        if platform == "lark" {
                            "https://open.larksuite.com/"
                        } else {
                            "https://open.feishu.cn/"
                        }
                    ));
                    assert_eq!(
                        post_from_raw(&inbound.raw_data, None).unwrap().text,
                        "Receipt\nDinner"
                    );
                    let mut legacy = bson::to_document(&message).unwrap();
                    legacy.remove("embedded_attachments");
                    legacy.remove("embedded_attachments_omitted");
                    let old: crate::models::channel_message::ChannelMessage =
                        bson::from_document(legacy).unwrap();
                    assert!(old.embedded_attachments.is_empty());
                    assert_eq!(old.embedded_attachments_omitted, 0);
                }
            }
        }
    }
}

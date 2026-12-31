pub mod aurinko;
pub mod discord;
pub mod lark;
pub mod meta;
pub mod meta_managed;
pub mod openclaw;
pub mod slack;
#[cfg(test)]
mod target_fixture;
pub mod telegram;
pub mod telegram_new;
pub(crate) mod text;
mod thread_facts;
mod thread_support;
#[cfg(test)]
mod thread_tests;
pub mod whatsapp;
mod whatsapp_managed;
pub mod x;

use std::sync::Arc;

use super::channel_platform::PlatformAdapter;
use super::provider_token_exchange_service::TokenExchangeCache;
use crate::errors::{AppError, AppResult};

// The private text planner owns individual receipts. Ordinary replies
// retain their diagnostics and must never invite replay of a sent prefix.
tokio::task_local! { static WORKSPACE_POST: (); }

pub(crate) async fn with_workspace_post<F: Future>(send: F) -> F::Output {
    WORKSPACE_POST.scope((), send).await
}

fn workspace_post() -> bool {
    WORKSPACE_POST.try_with(|_| ()).is_ok()
}

// Only a final success or client error can carry a confirmed refusal.
// In particular, a proxy's 5xx can include the body of an earlier response.
fn workspace_response(status: reqwest::StatusCode) -> AppResult<()> {
    if workspace_post() && !(status.is_success() || status.is_client_error()) {
        return Err(crate::services::channel_text_delivery::unconfirmed());
    }
    Ok(())
}

fn retry_seconds(value: &str) -> Option<u64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite())
        .map(|seconds| seconds.ceil().clamp(1.0, 86400.0) as u64)
}

fn retry_after(response: &reqwest::Response) -> u64 {
    response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(retry_seconds)
        .unwrap_or(1)
}

/// Verification errors describe the HTTP outcome, never a provider error body
/// (which may contain credentials or an HTML edge-proxy response).
fn check_token_verification_status(
    response: &reqwest::Response,
    endpoint: &str,
    rejected_credentials: &str,
) -> AppResult<()> {
    let status = response.status();
    match status.as_u16() {
        200..=299 => Ok(()),
        401 | 403 => Err(AppError::ValidationError(rejected_credentials.into())),
        429 => Err(AppError::RateLimitedWithRetry {
            retry_after: retry_after(response),
        }),
        _ => Err(AppError::ChannelPlatformError(format!(
            "{endpoint} failed (HTTP {})",
            status.as_u16()
        ))),
    }
}

#[cfg(test)]
async fn assert_token_verification_statuses(
    adapter: &dyn PlatformAdapter,
    server: &wiremock::MockServer,
    token: &str,
    endpoint: &str,
) {
    use axum::response::IntoResponse;
    use wiremock::{Mock, ResponseTemplate, matchers::any};
    for status in [401, 403, 429, 500, 503] {
        server.reset().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("Retry-After", "1.5")
                    .set_body_string(format!("<html>private provider response: {token}</html>")),
            )
            .expect(1)
            .mount(server)
            .await;
        let error = adapter
            .verify_bot_token(
                &reqwest::Client::new(),
                &super::channel_platform::BotCredentials::from(token),
            )
            .await
            .expect_err("HTTP rejection must not be parsed as success");
        if matches!(status, 401 | 403) {
            assert!(
                matches!(&error, AppError::ValidationError(message) if message.contains("rejected"))
            );
        } else if status != 429 {
            assert!(matches!(&error, AppError::ChannelPlatformError(message)
                if message == &format!("{endpoint} failed (HTTP {status})")));
        }
        let response = error.into_response();
        assert_eq!(
            response.status().as_u16(),
            match status {
                401 | 403 => 400,
                429 => 429,
                _ => 502,
            }
        );
        if status == 429 {
            assert_eq!(response.headers()["retry-after"], "2");
        }
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!body.contains(token));
        assert!(!body.contains("<html>"));
        server.verify().await;
    }
}

/// Single adapter registry. Lark/Feishu share the process-wide token exchange
/// cache with proxy callers. OpenClaw resolves for its separate integration,
/// but its descriptor disables channel-bot registration and webhook routes.
pub fn resolve_adapter(
    platform: &str,
    token_exchange_cache: &Arc<TokenExchangeCache>,
) -> AppResult<Box<dyn PlatformAdapter>> {
    #[cfg(test)]
    if platform == target_fixture::PLATFORM {
        return Ok(target_fixture::target_test_adapter());
    }
    let adapters = registered_adapters(token_exchange_cache);
    let supported = adapters
        .iter()
        .filter(|a| a.registration().enabled)
        .map(|a| a.platform_id())
        .collect::<Vec<_>>()
        .join(", ");
    adapters
        .into_iter()
        .find(|adapter| adapter.platform_id() == platform)
        .ok_or_else(|| {
            AppError::ValidationError(format!(
                "unsupported platform: {platform}. Supported: {supported}"
            ))
        })
}

/// Unknown legacy platforms and botless device channels have no outbound transport.
pub fn outbound_capabilities(
    platform: &str,
    cache: &Arc<TokenExchangeCache>,
) -> super::channel_platform::ChannelCapabilities {
    resolve_adapter(platform, cache)
        .map(|adapter| adapter.platform_capabilities())
        .unwrap_or_else(|_| unavailable_capabilities())
}

pub(crate) fn unavailable_capabilities() -> super::channel_platform::ChannelCapabilities {
    use super::channel_platform::{ChannelCapabilities, MediaCapabilities, OutboundCapabilities};
    ChannelCapabilities {
        outbound: OutboundCapabilities::NONE,
        media: MediaCapabilities::NONE,
        threads: Default::default(),
    }
}

pub fn conversation_capabilities(
    platform: &str,
    conversation_id: &str,
    cache: &Arc<TokenExchangeCache>,
) -> super::channel_platform::ChannelCapabilities {
    resolve_adapter(platform, cache)
        .map(|adapter| adapter.conversation_capabilities(conversation_id))
        .unwrap_or_else(|_| unavailable_capabilities())
}

pub enum RegisteredInterface {
    Messaging(Box<dyn PlatformAdapter>),
    Nyxbot(super::call_channels::profiles::Adapter),
}

pub fn registered_adapters(cache: &Arc<TokenExchangeCache>) -> Vec<Box<dyn PlatformAdapter>> {
    registered_interfaces(cache)
        .into_iter()
        .filter_map(|entry| match entry {
            RegisteredInterface::Messaging(adapter) => Some(adapter),
            _ => None,
        })
        .collect()
}

pub fn registered_interfaces(cache: &Arc<TokenExchangeCache>) -> Vec<RegisteredInterface> {
    let legacy: Vec<Box<dyn PlatformAdapter>> = vec![
        Box::new(telegram::TelegramAdapter::default()),
        Box::new(telegram_new::TelegramNewAdapter::default()),
        Box::new(discord::DiscordAdapter::default()),
        Box::new(lark::LarkFamilyAdapter::lark(cache.clone())),
        Box::new(lark::LarkFamilyAdapter::feishu(cache.clone())),
        Box::new(slack::SlackAdapter::default()),
        Box::new(whatsapp::WhatsAppAdapter),
        Box::new(x::XAdapter::default()),
        Box::new(openclaw::OpenClawAdapter),
        Box::new(aurinko::registered_adapter()),
        Box::new(meta::MetaAdapter::new(meta::Inbox::Messenger)),
        Box::new(meta::MetaAdapter::new(meta::Inbox::Instagram)),
    ];
    let mut entries: Vec<_> = legacy
        .into_iter()
        .map(RegisteredInterface::Messaging)
        .collect();
    use crate::models::channel_adapter::Profile;
    for profile in [
        Profile::TelnyxRelay,
        Profile::TelnyxSms,
        Profile::TwilioRelay,
        Profile::TwilioSms,
        Profile::ElevenlabsCustomLlm,
    ] {
        entries.push(RegisteredInterface::Nyxbot(
            super::call_channels::profiles::Adapter::new(profile),
        ));
    }
    entries
}

pub fn resolve_nyxbot_profile(
    id: &str,
    cache: &Arc<TokenExchangeCache>,
) -> AppResult<super::call_channels::profiles::Adapter> {
    registered_interfaces(cache)
        .into_iter()
        .find_map(|entry| match entry {
            RegisteredInterface::Nyxbot(adapter)
                if super::call_channels::profiles::id(adapter.profile()) == id =>
            {
                Some(adapter)
            }
            _ => None,
        })
        .ok_or_else(|| AppError::ValidationError("Unknown adapter or unsupported version".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aurinko_is_appended_and_legacy_adapters_keep_their_policies() {
        let adapters = registered_adapters(&Arc::new(TokenExchangeCache::new()));
        let platforms: Vec<_> = adapters
            .iter()
            .map(|adapter| adapter.platform_id())
            .collect();
        assert_eq!(
            platforms,
            [
                "telegram",
                "telegram-new",
                "discord",
                "lark",
                "feishu",
                "slack",
                "whatsapp",
                "x",
                "openclaw",
                "aurinko",
                "messenger",
                "instagram"
            ]
        );
        for adapter in &adapters[..9] {
            assert!(!adapter.serializes_lifecycle(), "{}", adapter.platform_id());
            assert!(
                !adapter.persists_reply_attempt(),
                "{}",
                adapter.platform_id()
            );
            assert!(!matches!(
                adapter.webhook_policy(b"{}"),
                super::super::channel_platform::WebhookPolicy::RetryAwareInline
            ));
        }
        assert!(adapters[9].serializes_lifecycle());
        assert!(adapters[9].persists_reply_attempt());
        for adapter in &adapters[10..] {
            assert!(adapter.serializes_lifecycle());
            assert!(adapter.atomic_inbound_admission());
            assert!(adapter.platform_webhook());
            assert!(!adapter.outbound_capabilities().initiated_send);
            assert_eq!(
                adapter.media_capabilities(),
                super::super::channel_platform::MediaCapabilities::NONE
            );
        }
    }

    #[test]
    fn unsupported_platform_lists_only_registrable_platforms() {
        let error = resolve_adapter("unknown", &Arc::new(TokenExchangeCache::new()))
            .err()
            .expect("unknown platform must fail");
        let AppError::ValidationError(message) = error else {
            panic!("expected validation error")
        };
        assert_eq!(
            message,
            "unsupported platform: unknown. Supported: telegram, telegram-new, discord, lark, feishu, slack, whatsapp, x, aurinko, messenger, instagram"
        );
        assert!(
            !resolve_adapter("openclaw", &Arc::new(TokenExchangeCache::new()))
                .unwrap()
                .registration()
                .enabled
        );
    }
    #[tokio::test]
    async fn outbound_capability_contract_for_every_registered_adapter() {
        use crate::services::channel_platform::{OutboundCapabilities, OutboundEdit};
        let adapters = registered_adapters(&Arc::new(TokenExchangeCache::new()));
        assert_eq!(adapters.len(), 12);
        // Force all native network attempts to an unreachable local proxy.
        // No real platform receives the dummy credentials used by this contract.
        let http = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .timeout(std::time::Duration::from_secs(1))
            .build()
            .unwrap();
        let edit = OutboundEdit {
            text: Some("updated".into()),
            metadata: None,
        };
        for adapter in adapters {
            let capabilities = adapter.outbound_capabilities();
            let (reply_to, thread) = match adapter.platform_id() {
                "telegram" | "telegram-new" | "slack" => (true, true),
                "whatsapp" | "aurinko" => (true, false),
                "messenger" | "instagram" => (false, false),
                "discord" | "lark" | "feishu" | "x" | "openclaw" => (false, false),
                unexpected => panic!("Add outbound transport contracts for {unexpected}"),
            };
            // Corresponding production request-builder tests exercise these
            // anchors and metadata keys (including deliberate ignored fields).
            assert_eq!(
                capabilities,
                OutboundCapabilities {
                    initiated_send: !matches!(
                        adapter.platform_id(),
                        "openclaw" | "aurinko" | "messenger" | "instagram"
                    ),
                    reply_to,
                    thread,
                    edit: matches!(
                        adapter.platform_id(),
                        "telegram" | "telegram-new" | "discord" | "slack" | "lark" | "feishu"
                    ),
                }
            );
            // Native overrides must fail with a transport/credential error, not
            // EditUnsupported. Wiremock tests separately prove platform acceptance.
            let result = adapter
                .edit_reply(&http, &"".into(), "chat", "123", &edit)
                .await;
            if capabilities.edit {
                assert!(
                    matches!(&result, Err(AppError::ChannelPlatformError(_))),
                    "{}: {result:?}",
                    adapter.platform_id()
                );
            }
            assert_eq!(
                matches!(result, Err(AppError::ChannelPlatformEditUnsupported)),
                !capabilities.edit,
                "{}",
                adapter.platform_id()
            );
        }
    }
}

#[cfg(test)]
mod media_tests;

#[cfg(test)]
mod media_contract {
    use super::*;
    use crate::services::channel_platform::*;

    #[tokio::test]
    async fn all_media_declarations_have_native_implementations() {
        let adapters = registered_adapters(&Arc::new(TokenExchangeCache::new()));
        assert_eq!(adapters.len(), 12);
        let http = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .timeout(std::time::Duration::from_millis(200))
            .build()
            .unwrap();
        for adapter in adapters {
            let expected = match adapter.platform_id() {
                "telegram" | "telegram-new" | "discord" | "slack" | "lark" | "feishu"
                | "whatsapp" => MediaCapabilities::ALL,
                "x" => MediaCapabilities {
                    inbound: &[MediaKind::Image, MediaKind::Video],
                    outbound: &[MediaKind::Image, MediaKind::Video],
                },
                "openclaw" | "aurinko" | "messenger" | "instagram" => MediaCapabilities::NONE,
                other => panic!("Pin the media declaration for {other}"),
            };
            assert_eq!(adapter.media_capabilities(), expected);
            let attachment = InboundAttachment {
                content_type: "image".into(),
                url: "https://invalid.example/file".into(),
                platform_message_id: None,
                file_key: None,
                image_key: None,
                filename: None,
                mime_type: None,
                size_bytes: None,
            };
            let credentials = BotCredentials {
                billing: None,
                token: "invalid",
                platform_bot_id: Some("123"),
                platform_secrets: None,
            };
            let fetched = adapter
                .fetch_attachment(&http, &credentials, &attachment, 10)
                .await;
            assert_eq!(
                matches!(fetched, Err(AppError::ChannelMediaUnsupported)),
                expected.inbound.is_empty(),
                "{}",
                adapter.platform_id()
            );
            if !expected.inbound.is_empty() {
                assert!(
                    matches!(
                        fetched,
                        Err(AppError::ChannelMediaFetchFailed(_)
                            | AppError::ChannelPlatformError(_))
                    ),
                    "{}: {fetched:?}",
                    adapter.platform_id()
                );
            }
            for &kind in expected.outbound {
                let reply = OutboundReply {
                    text: None,
                    metadata: None,
                    reply_to_platform_message_id: None,
                    attachments: vec![MaterializedAttachment {
                        kind,
                        bytes: bytes::Bytes::from_static(b"data"),
                        filename: None,
                        mime_type: None,
                        caption: None,
                    }],
                };
                let result = adapter.send_reply(&http, &credentials, "123", &reply).await;
                assert!(
                    matches!(result, Err(AppError::ChannelPlatformError(_))),
                    "{}: {result:?}",
                    adapter.platform_id()
                );
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn notice_round3_workspace_rate_limits_are_structured_only_on_confirmed_refusal() {
    use super::channel_platform::{BotCredentials, OutboundReply};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};
    let server = MockServer::start().await;
    let http = reqwest::Client::new();
    let credentials = BotCredentials {
        token: "test",
        platform_bot_id: Some("123"),
        platform_secrets: None,
        billing: None,
    };
    let reply = OutboundReply {
        text: Some("Request".into()),
        metadata: None,
        attachments: Vec::new(),
        reply_to_platform_message_id: None,
    };
    let x = x::XAdapter {
        api_base: Some(server.uri()),
    };
    for status in [429, 503] {
        server.reset().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("Retry-After", "41")
                    .set_body_json(serde_json::json!({"error":{"code":130429}})),
            )
            .expect(2)
            .mount(&server)
            .await;
        let expected = (status == 429).then_some(41);
        let error = with_workspace_post(x.send_reply(&http, &credentials, "999", &reply))
            .await
            .unwrap_err();
        assert_eq!(error.retry_after_seconds(), expected);
        let error = with_workspace_post(whatsapp::send_outcome_at(
            &http,
            &credentials,
            "999",
            &reply,
            &server.uri(),
        ))
        .await
        .map_or_else(|e| e, |outcome| outcome.error.unwrap());
        assert_eq!(error.retry_after_seconds(), expected);
        server.verify().await;
    }
}

#[cfg(test)]
async fn reminder_error(
    platform: &str,
    status: u16,
    body: serde_json::Value,
    private: bool,
) -> AppError {
    use super::channel_platform::{BotCredentials, OutboundReply};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{any, path},
    };
    let server = MockServer::start().await;
    let base = server.uri();
    let http = reqwest::Client::new();
    let credentials = BotCredentials {
        token: "app:secret",
        platform_bot_id: Some("123"),
        platform_secrets: None,
        billing: None,
    };
    let reply = OutboundReply {
        text: Some("Request".into()),
        metadata: None,
        attachments: Vec::new(),
        reply_to_platform_message_id: None,
    };
    if matches!(platform, "lark" | "feishu") {
        Mock::given(path("/open-apis/auth/v3/tenant_access_token/internal"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"code":0,"tenant_access_token":"tenant","expire":7200}),
            ))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(any())
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .expect(1)
        .mount(&server)
        .await;
    let send = async {
        if platform == "whatsapp" {
            return whatsapp::send_outcome_at(&http, &credentials, "999", &reply, &base)
                .await
                .and_then(|outcome| outcome.into_result());
        }
        let adapter: Box<dyn PlatformAdapter> = match platform {
            "slack" => Box::new(slack::SlackAdapter::media_test_adapter(&base)),
            "discord" => Box::new(discord::DiscordAdapter::media_test_adapter(&base)),
            "lark" | "feishu" => {
                Box::new(lark::LarkFamilyAdapter::media_test_adapter(&base, platform))
            }
            "x" => Box::new(x::XAdapter {
                api_base: Some(base),
            }),
            "telegram" => Box::new(telegram::TelegramAdapter::media_test_adapter(&base)),
            "telegram-new" => Box::new(telegram_new::TelegramNewAdapter::media_test_adapter(&base)),
            _ => unreachable!(),
        };
        adapter.send_reply(&http, &credentials, "999", &reply).await
    };
    let result = if private {
        with_workspace_post(send).await
    } else {
        send.await
    };
    server.verify().await;
    result.unwrap_err()
}

#[cfg(test)]
#[tokio::test]
async fn notice_round5_whatsapp_confirmed_non_send_reaches_the_private_planner_only() {
    for code in [190, 131030, 10, 200, 100, 131047, 131026, 131051, 131053] {
        let body = serde_json::json!({"error":{"code":code}});
        if matches!(code, 190 | 131030) {
            assert!(matches!(
                reminder_error("whatsapp", 400, body.clone(), false).await,
                AppError::ChannelPlatformError(_)
            ));
        }
        let error = reminder_error("whatsapp", 400, body, true).await;
        assert!(
            matches!(error, AppError::ChannelConversationNotReachable(_)),
            "Graph error {code} lost refusal evidence"
        );
    }
    assert!(matches!(
        reminder_error(
            "whatsapp",
            400,
            serde_json::json!({"error":{"code":999}}),
            true
        )
        .await,
        AppError::ChannelPlatformError(_)
    ));
}

#[cfg(test)]
#[tokio::test]
async fn notice_round5_server_errors_with_platform_codes_never_release_the_group() {
    use serde_json::json;
    for (platform, status, body) in [
        ("lark", 400, json!({"code":230002})),
        ("feishu", 200, json!({"code":230002})),
        ("slack", 200, json!({"ok":false,"error":"is_archived"})),
        (
            "discord",
            403,
            json!({"code":50001,"message":"Missing Access"}),
        ),
    ] {
        assert!(
            matches!(
                reminder_error(platform, status, body, true).await,
                AppError::ChannelConversationNotReachable(_)
            ),
            "{platform}"
        );
    }
    let mut released = Vec::new();
    for (platform, status, body) in [
        ("lark", 503, json!({"code":230002})),
        ("feishu", 503, json!({"code":230002})),
        ("slack", 503, json!({"ok":false,"error":"is_archived"})),
        (
            "discord",
            503,
            json!({"code":50001,"message":"Missing Access"}),
        ),
        ("whatsapp", 503, json!({"error":{"code":131026}})),
        ("x", 503, json!({"detail":"recipient cannot receive"})),
        (
            "telegram",
            503,
            json!({"ok":false,"error_code":429,"parameters":{"retry_after":32}}),
        ),
        (
            "telegram-new",
            503,
            json!({"ok":false,"error_code":403,"description":"bot was blocked by the user"}),
        ),
        ("telegram", 302, json!({"ok":false,"error_code":429})),
        ("telegram-new", 400, json!({"ok":false,"error_code":500})),
        (
            "lark",
            400,
            json!({"code":-1,"msg":"bot can not be outside the group"}),
        ),
        (
            "discord",
            400,
            json!({"code":-1,"message":"Missing Access"}),
        ),
        (
            "slack",
            200,
            json!({"ok":false,"error":"unknown_is_archived"}),
        ),
    ] {
        let error = reminder_error(platform, status, body, true).await;
        if !matches!(error, AppError::ChannelPlatformError(ref message) if !message.starts_with("Telegram send failed:"))
        {
            released.push((platform, status));
        }
    }
    assert!(
        released.is_empty(),
        "uncertain response treated as confirmed by {released:?}"
    );
}

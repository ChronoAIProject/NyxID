use serde::{Deserialize, Serialize};

pub use super::channel_registration::{BotCredentials, RegistrationDescriptor, RegistrationValues};
use crate::errors::AppResult;

/// Tracks safe read-only failures and subscription effects across interrupted setup.
#[derive(Default)]
pub struct WebhookSetupProgress {
    read_only_safe: std::sync::atomic::AtomicBool,
    mutation_started: std::sync::atomic::AtomicBool,
}

impl WebhookSetupProgress {
    pub fn mark_mutation_started(&self) {
        self.mutation_started
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn mutation_started(&self) -> bool {
        self.mutation_started
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn mark_read_only_safe(&self) {
        self.read_only_safe
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn read_only_safe(&self) -> bool {
        self.read_only_safe
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// NyxBot channel family; managed Telegram keeps its raw provider slug on
/// bot/route rows while the channel uses Telegram's runtime contract.
pub(crate) fn canonical_platform(platform: &str) -> &str {
    match platform {
        "telegram-new" => "telegram",
        other => other,
    }
}

/// The platform name used in model instructions and delivery notices.
pub fn platform_name(platform: &str) -> String {
    match platform {
        "telegram-new" => "Telegram".into(),
        "whatsapp" => "WhatsApp".into(),
        "x" | "twitter" => "X".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// Server-scoped callback retained through adapter credential, upload and retry
/// awaits. No header or tool argument can install it. Unrelated sends do no I/O.
pub(crate) type PostEffectGuard =
    std::sync::Arc<dyn Fn() -> futures::future::BoxFuture<'static, AppResult<()>> + Send + Sync>;

pub(crate) async fn with_post_effect_guard<F: std::future::Future>(
    guard: PostEffectGuard,
    send: F,
) -> F::Output {
    let guard = match POST_EFFECT_GUARD.try_with(Clone::clone) {
        Ok(parent) => std::sync::Arc::new(move || {
            let parent = parent.clone();
            let guard = guard.clone();
            Box::pin(async move {
                parent().await?;
                guard().await
            }) as futures::future::BoxFuture<'static, AppResult<()>>
        }),
        Err(_) => guard,
    };
    POST_EFFECT_GUARD.scope(guard, send).await
}

pub(crate) async fn revalidate_post_effect() -> AppResult<()> {
    if let Ok(guard) = POST_EFFECT_GUARD.try_with(Clone::clone) {
        guard().await?;
    }
    Ok(())
}

tokio::task_local! {
    static POST_EFFECT_GUARD: PostEffectGuard;
    static PROVIDER_ATTEMPT: std::sync::Arc<std::sync::atomic::AtomicBool>;
}

pub(crate) async fn track_provider_attempt<F: std::future::Future>(
    progress: std::sync::Arc<std::sync::atomic::AtomicBool>,
    send: F,
) -> F::Output {
    PROVIDER_ATTEMPT.scope(progress, send).await
}

/// Called immediately before provider I/O; the enclosing image attempt keeps
/// this evidence even if its send future is cancelled or times out.
pub(crate) async fn mark_provider_attempt() -> AppResult<()> {
    revalidate_post_effect().await?;
    super::channel_turn_preparation::effect().await?;
    super::channel_image_preparation::effect().await?;
    super::channel_text_preparation::effect().await?;
    let _ = PROVIDER_ATTEMPT.try_with(|progress| {
        progress.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    Ok(())
}

/// Adapter send evidence. WhatsApp returns `Err` only when no message could
/// have been accepted. Once acceptance is possible, the outcome retains IDs
/// and an optional failure; callers persist that evidence before returning it.
/// Default hooks retain the legacy error semantics of other adapters.
pub struct SendOutcome {
    pub final_id: Option<String>,
    pub delivered_kinds: Option<Vec<MediaKind>>,
    pub observation: Option<crate::models::channel_delivery::PlatformSendRecord>,
    pub error: Option<crate::errors::AppError>,
}
impl SendOutcome {
    pub fn legacy(final_id: Option<String>) -> Self {
        Self {
            final_id,
            delivered_kinds: None,
            observation: None,
            error: None,
        }
    }
    pub fn into_result(self) -> AppResult<Option<String>> {
        match self.error {
            Some(error) => Err(error),
            None => Ok(self.final_id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Ingestion {
    Webhook,
    Poll { min_interval_secs: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialResolution {
    StoredToken,
    OAuthConnection {
        provider_slug: &'static str,
        required_scopes: &'static [&'static str],
    },
}

pub struct PollOutcome {
    pub messages: Vec<InboundMessage>,
    pub cursor: Option<String>,
    pub backoff: Option<std::time::Duration>,
    /// Locally authored operational notice, never upstream response text.
    pub notice: Option<String>,
}

impl std::fmt::Debug for PollOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollOutcome")
            .field("message_count", &self.messages.len())
            .field("backoff", &self.backoff)
            .finish_non_exhaustive()
    }
}

/// Verified bot identity returned by the platform after token validation.
#[derive(Debug, Clone)]
pub struct BotIdentity {
    pub platform_bot_id: String,
    pub platform_bot_username: String,
    /// Human-readable bot name when the platform reports one (Telegram's
    /// `first_name`); used as the default label when none is supplied.
    pub display_name: Option<String>,
}

/// A normalized inbound message parsed from any platform's webhook payload.
#[derive(Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    pub platform_message_id: String,
    /// Platform-native conversation/chat identifier
    pub conversation_id: String,
    /// Conversation type: "private", "group", "channel"
    pub conversation_type: String,
    pub sender_platform_id: String,
    pub sender_display_name: Option<String>,
    /// Content category: "text", "image", "file", "audio", "video", "unknown"
    pub content_type: String,
    pub text: Option<String>,
    pub attachments: Vec<InboundAttachment>,
    /// Internal provider selectors, persisted separately and excluded from callbacks.
    #[serde(skip)]
    pub(crate) embedded_attachments: Vec<crate::models::channel_message::StoredAttachment>,
    #[serde(skip)]
    pub(crate) embedded_attachments_omitted: usize,
    /// Platform message ID that this message is a reply to (if threaded)
    pub reply_to_platform_message_id: Option<String>,
    /// Thread or topic identifier (platform-specific)
    pub thread_id: Option<String>,
    /// Ephemeral raw webhook payload for the callback; never audit or log content.
    pub raw_data: serde_json::Value,
}

/// A file or media attachment on an inbound message.
#[derive(Clone, Serialize, Deserialize)]
pub struct InboundAttachment {
    /// Content category: "image", "file", "audio", "video"
    pub content_type: String,
    /// Download URL (may require bot token to fetch)
    pub url: String,
    /// Platform-native message ID needed by providers such as Lark/Feishu to
    /// dereference opaque resource keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_message_id: Option<String>,
    /// Provider file handle, when the platform exposes one directly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_key: Option<String>,
    /// Provider image handle, when the platform exposes one directly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_key: Option<String>,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Adapter-declared normalized media types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    File,
    Audio,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::File => "file",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct MediaCapabilities {
    pub inbound: &'static [MediaKind],
    pub outbound: &'static [MediaKind],
}
impl MediaCapabilities {
    pub const NONE: Self = Self {
        inbound: &[],
        outbound: &[],
    };
    pub const ALL: Self = Self {
        inbound: &[
            MediaKind::Image,
            MediaKind::File,
            MediaKind::Audio,
            MediaKind::Video,
        ],
        outbound: &[
            MediaKind::Image,
            MediaKind::File,
            MediaKind::Audio,
            MediaKind::Video,
        ],
    };
}

/// Public request shape. Sources and captions never enter persistent storage.
#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OutboundAttachment {
    pub kind: MediaKind,
    pub source: OutboundMediaSource,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub caption: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutboundMediaSource {
    Url { url: String },
    Base64 { data: String },
}

/// Internal adapter boundary: all sources have been validated and materialized.
#[derive(Clone, Serialize, Deserialize)]
pub struct MaterializedAttachment {
    pub kind: MediaKind,
    pub bytes: bytes::Bytes,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub caption: Option<String>,
}

pub struct FetchedMedia {
    pub bytes: bytes::Bytes,
    pub mime_type: Option<String>,
    /// An original source/provider name, never a synthesized download fallback.
    pub filename: Option<String>,
}

macro_rules! redacted_media_debug {
    ($($ty:ty),+) => {$(
        impl std::fmt::Debug for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($ty), "([REDACTED])"))
            }
        }
    )+};
}
redacted_media_debug!(
    InboundMessage,
    InboundAttachment,
    OutboundAttachment,
    OutboundMediaSource,
    MaterializedAttachment,
    FetchedMedia
);

/// Additive discovery response, keeping the transport declaration independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ChannelCapabilities {
    #[serde(flatten)]
    pub outbound: OutboundCapabilities,
    pub media: MediaCapabilities,
    #[serde(flatten)]
    pub threads: ThreadCapabilities,
}

/// Implemented thread operations, independent of legacy outbound flags.
/// Missing declarations fail closed for old clients and unsupported adapters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct ThreadCapabilities {
    #[schema(required)]
    pub thread_reply: bool,
    #[schema(required)]
    pub thread_follow: bool,
    #[schema(required)]
    pub thread_history: bool,
    /// The platform classifies the thread as private while still exposing a
    /// durable shared thread (Aurinko mailbox threads).
    #[serde(skip_serializing_if = "is_false")]
    #[schema(required = false)]
    pub private_thread: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// What the native outbound transport actually preserves. Contract-tested in channel_adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OutboundCapabilities {
    /// Can deliver to a conversation without an inbound anchor.
    pub initiated_send: bool,
    /// Honors OutboundReply.reply_to_platform_message_id.
    pub reply_to: bool,
    /// Reads a thread key from metadata; adapter documentation names the keys.
    pub thread: bool,
    /// Implements edit_reply natively.
    pub edit: bool,
}

impl OutboundCapabilities {
    pub const NONE: Self = Self {
        initiated_send: false,
        reply_to: false,
        thread: false,
        edit: false,
    };
}

/// Channel-owned classification of upstream refusals. Matched refusals expose only
/// adapter-owned markers; other failures retain up to 200 characters of diagnostic detail.
pub fn classify_upstream_refusal(
    platform: &str,
    description: &str,
    markers: &[&str],
) -> crate::errors::AppError {
    let normalized = description.to_lowercase();
    if let Some(marker) = markers
        .iter()
        .find(|marker| normalized.contains(&marker.to_lowercase()))
    {
        crate::errors::AppError::ChannelConversationNotReachable(format!("{platform}: {marker}"))
    } else {
        let description: String = description.chars().take(200).collect();
        crate::errors::AppError::ChannelPlatformError(format!(
            "{platform} send failed: {description}"
        ))
    }
}

/// A reply to send back to the chat platform.
#[derive(Clone, Serialize, Deserialize)]
pub struct OutboundReply {
    #[serde(default)]
    pub attachments: Vec<MaterializedAttachment>,
    pub text: Option<String>,
    /// Platform message ID to reply to (for threading)
    pub reply_to_platform_message_id: Option<String>,
    /// Platform-specific metadata (e.g. parse mode, keyboard markup)
    pub metadata: Option<serde_json::Value>,
}

/// A previously-sent outbound message edit.
#[derive(Clone, Serialize, Deserialize)]
pub struct OutboundEdit {
    pub text: Option<String>,
    /// Platform-specific metadata for edit operations (e.g. Lark cards).
    pub metadata: Option<serde_json::Value>,
}

impl std::fmt::Debug for OutboundReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundReply")
            .field("content", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for OutboundEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundEdit")
            .field("content", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Result of a live webhook subscription check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveWebhookStatus {
    pub registered: bool,
    /// Stable `channel_bot_health::codes` value when not registered.
    pub error: Option<&'static str>,
}

impl LiveWebhookStatus {
    pub fn registered() -> Self {
        Self {
            registered: true,
            error: None,
        }
    }

    pub fn missing(code: &'static str) -> Self {
        Self {
            registered: false,
            error: Some(code),
        }
    }
}

/// Decrypted, platform-specific webhook verification material prepared by the
/// handler. Secrets never live on persisted model structs.
#[derive(Clone, Default)]
pub struct PlatformVerifySecrets {
    values: std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
}

impl PlatformVerifySecrets {
    pub fn insert(&mut self, name: &str, value: String) {
        self.values
            .insert(name.to_string(), zeroize::Zeroizing::new(value));
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(|value| value.as_str())
    }
}

impl<const N: usize> From<[(&str, &str); N]> for PlatformVerifySecrets {
    fn from(values: [(&str, &str); N]) -> Self {
        let mut secrets = Self::default();
        for (name, value) in values {
            secrets.insert(name, value.to_string());
        }
        secrets
    }
}

impl std::fmt::Debug for PlatformVerifySecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.values.is_empty() {
            return f
                .debug_struct("PlatformVerifySecrets")
                .field("values", &Option::<()>::None)
                .finish();
        }
        f.debug_map()
            .entries(self.values.keys().map(|key| (key, "[REDACTED]")))
            .finish()
    }
}

/// Webhook payload after platform-specific verification and preprocessing.
#[derive(Debug, Clone)]
pub struct PreparedWebhook {
    pub body: Vec<u8>,
    pub challenge_response: Option<serde_json::Value>,
    /// Verified evidence that this bot's webhook is receiving its own events.
    pub activate_bot: bool,
}

/// Ordinary and deferred responses wait for admission. Challenge-only
/// responses perform no relay work. RetryAwareInline owns a separate protocol.
pub enum WebhookPolicy {
    Inline,
    RetryAwareInline,
    Deferred(serde_json::Value),
    Challenge(serde_json::Value),
}

pub fn insert_reply_context(metadata: &mut Option<serde_json::Value>, key: &str, value: &str) {
    if let Some(object) = metadata
        .get_or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
    {
        object
            .entry(key)
            .or_insert_with(|| serde_json::json!(value));
    }
}

/// Trait that each chat platform (Telegram, Discord, Lark, Feishu) implements
/// to normalize webhook verification, message parsing, and reply sending.
#[async_trait::async_trait]
#[allow(
    clippy::double_must_use,
    reason = "async_trait adds must_use to its generated boxed futures"
)]
pub trait PlatformAdapter: Send + Sync {
    /// Ephemeral indicator only. Never stores a message or consumes a reply claim.
    async fn send_typing(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _conversation_id: &str,
        _thread_id: Option<&str>,
    ) -> AppResult<bool> {
        Ok(false)
    }

    fn supports_text_reply(&self) -> bool {
        true
    }
    fn supports_text_ingress(&self) -> bool {
        self.registration().webhook_ingestion || matches!(self.ingestion(), Ingestion::Poll { .. })
    }

    fn activity_descriptors(
        &self,
    ) -> &'static [super::channel_activity_service::ActivityDescriptor] {
        &[]
    }
    fn activity_metadata(
        &self,
        _inbound: &InboundMessage,
    ) -> Option<crate::models::channel_activity::ActivityMetadata> {
        None
    }

    /// Only called for admission paths that require a durable identity.
    /// Invalid IDs must never fall back to an owner-only insert.
    fn inbound_identity<'a>(
        &self,
        _event: &'a str,
        _activity: Option<&str>,
    ) -> Option<(&'static str, &'a str)> {
        None
    }

    fn atomic_inbound_admission(&self) -> bool {
        false
    }

    /// Persist authenticated protocol state before any event is admitted.
    async fn apply_webhook_state(
        &self,
        _db: &mongodb::Database,
        _bot: &crate::models::channel_bot::ChannelBot,
        _body: &[u8],
        _snapshot: &super::channel_verification_service::CredentialSnapshot,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn authorize_inbound(
        &self,
        _db: &mongodb::Database,
        _http: &reqwest::Client,
        _keys: &crate::crypto::aes::EncryptionKeys,
        _bot: &crate::models::channel_bot::ChannelBot,
        _inbound: &InboundMessage,
    ) -> AppResult<()> {
        Ok(())
    }
    async fn send_reply_outcome(
        &self,
        http: &reqwest::Client,
        credentials: &BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<SendOutcome> {
        self.send_reply(http, credentials, conversation_id, reply)
            .await
            .map(SendOutcome::legacy)
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_bound_reply_outcome(
        &self,
        db: &mongodb::Database,
        http: &reqwest::Client,
        bot: &crate::models::channel_bot::ChannelBot,
        original: &crate::models::channel_message::ChannelMessage,
        credentials: &BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
        thread_target: Option<&super::channel_thread_service::ThreadReplyTarget>,
    ) -> AppResult<SendOutcome> {
        if let Some(target) = thread_target {
            if self.platform_id() != bot.platform || !target.matches(bot, original, conversation_id)
            {
                return Err(super::channel_thread_service::unavailable());
            }
            return self
                .send_bound_thread_reply(
                    db,
                    http,
                    bot,
                    original,
                    credentials,
                    conversation_id,
                    target,
                    reply,
                )
                .await
                .map(SendOutcome::legacy);
        }
        // Preserve adapter-specific send_bound_reply fences and persisted attempts.
        self.send_bound_reply(db, http, bot, original, credentials, conversation_id, reply)
            .await
            .map(SendOutcome::legacy)
    }
    fn receipt_observations(
        &self,
        _prepared_body: &[u8],
    ) -> Vec<super::channel_delivery_service::ReceiptObservation> {
        Vec::new()
    }

    fn records_verification_result(&self) -> bool {
        false
    }
    /// Platform identifier (e.g. "telegram", "discord", "lark", "feishu").
    fn platform_id(&self) -> &str;

    fn outbound_capabilities(&self) -> OutboundCapabilities;
    fn media_capabilities(&self) -> MediaCapabilities;

    /// Whether a concrete address can be used without an inbound message.
    fn is_addressable_target(&self, _target: &str) -> bool {
        true
    }

    fn platform_capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            outbound: self.outbound_capabilities(),
            media: self.media_capabilities(),
            threads: self.thread_capabilities(),
        }
    }

    /// Pure projection of the resolved target. Overrides may narrow platform support.
    fn conversation_capabilities(&self, _target: &str) -> ChannelCapabilities {
        self.platform_capabilities()
    }

    fn thread_follow_guidance(&self) -> &'static str {
        "Following needs access to ordinary messages and replies in this chat. Earlier message bodies may be unavailable; NyxID never requests extra permissions automatically."
    }

    fn thread_capabilities(&self) -> ThreadCapabilities {
        ThreadCapabilities::default()
    }

    /// Dormant hooks: only the thread service may supply a bound target.
    async fn resolve_thread(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _facts: &crate::models::channel_thread::ChannelThreadFacts,
        _ancestors: &[crate::models::channel_thread::ChannelThreadFacts],
    ) -> AppResult<Option<crate::models::channel_thread::ChannelThreadFacts>> {
        Ok(None)
    }

    async fn send_thread_reply(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _target: &super::channel_thread_service::ThreadReplyTarget,
        _reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        Err(super::channel_thread_service::unavailable())
    }

    /// Bound replies may need adapter-owned persistence barriers in addition
    /// to native thread targeting. The default preserves the PR C path.
    #[allow(clippy::too_many_arguments)]
    async fn send_bound_thread_reply(
        &self,
        _db: &mongodb::Database,
        http: &reqwest::Client,
        _bot: &crate::models::channel_bot::ChannelBot,
        _original: &crate::models::channel_message::ChannelMessage,
        credentials: &BotCredentials<'_>,
        _conversation_id: &str,
        target: &super::channel_thread_service::ThreadReplyTarget,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        self.send_thread_reply(http, credentials, target, reply)
            .await
    }

    async fn thread_history(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _target: &super::channel_thread_service::ThreadReplyTarget,
        _before: chrono::DateTime<chrono::Utc>,
    ) -> AppResult<super::channel_thread_service::ThreadHistory> {
        Ok(super::channel_thread_service::ThreadHistory {
            messages: Vec::new(),
            partial: true,
        })
    }

    /// Positive platform evidence only; unknown addressing never means a mention.
    /// Root resolution and sender authorization happen after this pure extraction.
    fn thread_facts(
        &self,
        _inbound: &InboundMessage,
        _bot: &crate::models::channel_bot::ChannelBot,
        _bot_user_id: Option<&str>,
    ) -> Option<crate::models::channel_thread::ChannelThreadFacts> {
        None
    }

    fn display_name(&self) -> &str {
        self.platform_id()
    }

    async fn fetch_attachment(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _attachment: &InboundAttachment,
        _max_bytes: u64,
    ) -> AppResult<FetchedMedia> {
        Err(crate::errors::AppError::ChannelMediaUnsupported)
    }

    /// The bot's own user ID on the platform when it differs from
    /// `platform_bot_id` and the platform can tell it (Lark: the bot's
    /// `open_id`, which mentions of it carry). Best effort.
    async fn bot_user_id(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }

    /// The display name of a group or channel the bot is in, when the
    /// platform can tell it (best effort; `None` when unknown).
    async fn chat_title(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _conversation_id: &str,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }

    fn ingestion(&self) -> Ingestion {
        Ingestion::Webhook
    }

    fn credential_resolution(&self) -> CredentialResolution {
        CredentialResolution::StoredToken
    }

    async fn poll_inbound(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _cursor: Option<&str>,
    ) -> AppResult<PollOutcome> {
        Err(super::channel_managed::unavailable())
    }

    fn serializes_lifecycle(&self) -> bool {
        false
    }

    fn persists_reply_attempt(&self) -> bool {
        false
    }

    /// Whether upstream message IDs repeat across chats (Telegram numbers each
    /// chat from 1), so a platform message ID alone cannot identify a message.
    fn message_ids_are_chat_scoped(&self) -> bool {
        false
    }

    async fn retryable_webhook(
        &self,
        _context: &super::channel_retry_ingress::IngressContext<'_>,
        _bot_id: &str,
        _headers: &axum::http::HeaderMap,
        _query: &std::collections::HashMap<String, String>,
        _body: &[u8],
    ) -> AppResult<Option<String>> {
        Err(crate::errors::AppError::BadRequest(
            "Unsupported webhook protocol".into(),
        ))
    }

    async fn setup_bot_webhook(
        &self,
        _db: &mongodb::Database,
        http: &reqwest::Client,
        _bot: &crate::models::channel_bot::ChannelBot,
        token: &str,
        url: &str,
        secret: &str,
    ) -> AppResult<()> {
        self.register_webhook(http, token, url, secret).await
    }

    async fn remove_bot_webhook(
        &self,
        _db: &mongodb::Database,
        http: &reqwest::Client,
        _bot: &crate::models::channel_bot::ChannelBot,
        token: &str,
    ) -> AppResult<()> {
        self.register_webhook(http, token, "", "").await
    }

    // Preserve the legacy send arguments while supplying persisted bot/message
    // authority to adapters that fence irreversible sends.
    #[allow(clippy::too_many_arguments)]
    async fn send_bound_reply(
        &self,
        _db: &mongodb::Database,
        http: &reqwest::Client,
        _bot: &crate::models::channel_bot::ChannelBot,
        _original: &crate::models::channel_message::ChannelMessage,
        credentials: &BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        self.send_reply(http, credentials, conversation_id, reply)
            .await
    }

    fn platform_credentials(&self) -> Option<super::channel_managed::PlatformCredentialDescriptor> {
        None
    }

    fn managed_onboarding(&self) -> Option<super::channel_managed::ManagedOnboardingDescriptor> {
        None
    }

    fn platform_webhook(&self) -> bool {
        false
    }

    fn platform_subscription_content_type(&self) -> &'static str {
        "text/plain; charset=utf-8"
    }

    fn connection_webhook_configured(&self, _credentials: &PlatformVerifySecrets) -> bool {
        false
    }

    async fn setup_connection_webhook(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _bot: &crate::models::channel_bot::ChannelBot,
        _webhook_url: &str,
        _progress: &WebhookSetupProgress,
    ) -> AppResult<()> {
        Err(super::channel_managed::unavailable())
    }

    async fn remove_connection_webhook(
        &self,
        _http: &reqwest::Client,
        _credentials: &PlatformVerifySecrets,
        _bot_id: &str,
    ) -> AppResult<()> {
        Err(super::channel_managed::unavailable())
    }

    #[cfg(test)]
    fn test_api_base(&self) -> Option<&str> {
        None
    }

    /// Read-only check of the platform's live webhook subscription for this
    /// bot. `None` means the platform has no such check.
    async fn connection_webhook_status(
        &self,
        _http: &reqwest::Client,
        _credentials: &PlatformVerifySecrets,
        _bot: &crate::models::channel_bot::ChannelBot,
        _webhook_url: &str,
    ) -> AppResult<Option<LiveWebhookStatus>> {
        Ok(None)
    }

    fn platform_subscription_handshake(
        &self,
        _credentials: &PlatformVerifySecrets,
        _query: &std::collections::HashMap<String, String>,
    ) -> AppResult<String> {
        Err(super::channel_managed::unavailable())
    }

    /// Reject malformed public handshakes before storage or decryption.
    fn validate_platform_subscription(
        &self,
        _query: &std::collections::HashMap<String, String>,
    ) -> AppResult<()> {
        Err(super::channel_managed::unavailable())
    }

    /// Storage field and value identifying bots that share a managed callback.
    fn managed_webhook_scope(
        &self,
        _bot: &crate::models::channel_bot::ChannelBot,
    ) -> Option<(&'static str, String)> {
        None
    }

    async fn remove_managed_webhook_override(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _bot: &crate::models::channel_bot::ChannelBot,
    ) -> AppResult<()> {
        Err(super::channel_managed::unavailable())
    }

    async fn platform_webhook_targets(
        &self,
        _credentials: &PlatformVerifySecrets,
        _headers: &axum::http::HeaderMap,
        _body: &[u8],
    ) -> AppResult<Vec<String>> {
        Err(super::channel_managed::unavailable())
    }

    async fn complete_managed_onboarding(
        &self,
        _http: &reqwest::Client,
        _credentials: &PlatformVerifySecrets,
        _input: &super::channel_managed::ManagedOnboardingInput,
    ) -> AppResult<super::channel_managed::ManagedOnboardingResult> {
        Err(super::channel_managed::unavailable())
    }

    #[allow(clippy::too_many_arguments)]
    async fn setup_managed_bot(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _bot: &crate::models::channel_bot::ChannelBot,
        _webhook_url: &str,
        _verify_token: &str,
        _pin: &str,
        _progress: &super::channel_managed::ManagedProgress,
    ) -> AppResult<crate::models::channel_bot::ManagedBotSetup> {
        Err(super::channel_managed::unavailable())
    }

    async fn reregister_managed_bot(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _pin: &str,
    ) -> AppResult<String> {
        Err(super::channel_managed::unavailable())
    }

    fn registration(&self) -> RegistrationDescriptor {
        RegistrationDescriptor::default()
    }

    fn registration_token(
        &self,
        fields: &RegistrationValues<'_>,
    ) -> AppResult<zeroize::Zeroizing<String>> {
        Ok(zeroize::Zeroizing::new(
            fields.get("bot_token").unwrap_or_default().to_string(),
        ))
    }

    fn updated_token(
        &self,
        _current: &str,
        fields: &RegistrationValues<'_>,
    ) -> AppResult<Option<zeroize::Zeroizing<String>>> {
        Ok(fields
            .get("bot_token")
            .map(|token| zeroize::Zeroizing::new(token.to_string())))
    }

    fn updated_token_error(&self, error: crate::errors::AppError) -> crate::errors::AppError {
        error
    }

    fn validate_stored_verification(
        &self,
        _bot: &crate::models::channel_bot::ChannelBot,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn build_verify_secrets(
        &self,
        keys: &crate::crypto::aes::EncryptionKeys,
        bot: &crate::models::channel_bot::ChannelBot,
    ) -> AppResult<PlatformVerifySecrets> {
        self.registration().verification_secrets(keys, bot).await
    }

    fn webhook_policy(&self, _body: &[u8]) -> WebhookPolicy {
        WebhookPolicy::Inline
    }

    /// Opt in only when repeated message IDs identify retries, not edits.
    fn supports_verified_forwarding(&self) -> bool {
        false
    }

    fn dedup_inbound_by_platform_message_id(&self) -> bool {
        false
    }

    fn subscription_handshake(
        &self,
        _bot: &crate::models::channel_bot::ChannelBot,
        _query: &std::collections::HashMap<String, String>,
    ) -> AppResult<String> {
        Err(crate::errors::AppError::Forbidden(
            "Subscription handshake is not supported".to_string(),
        ))
    }

    fn reply_context(
        &self,
        thread_id: Option<&str>,
        created_at: chrono::DateTime<chrono::Utc>,
        metadata: &mut Option<serde_json::Value>,
    ) {
        super::channel_adapters::discord::apply_interaction_context(
            thread_id, created_at, metadata,
        );
    }

    fn supports_reply_metadata(&self, _metadata: &serde_json::Value) -> bool {
        false
    }

    /// Verify and preprocess the webhook payload before parsing. Adapters may
    /// return a platform challenge response or a transformed body (for example,
    /// an already-decrypted Lark event payload).
    async fn prepare_webhook(
        &self,
        bot: &crate::models::channel_bot::ChannelBot,
        secrets: Option<&PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> AppResult<PreparedWebhook> {
        self.verify_webhook(bot, secrets, headers, body).await?;
        Ok(PreparedWebhook {
            body: body.to_vec(),
            challenge_response: None,
            activate_bot: true,
        })
    }

    /// Verify the incoming webhook signature or secret headers.
    async fn verify_webhook(
        &self,
        bot: &crate::models::channel_bot::ChannelBot,
        secrets: Option<&PlatformVerifySecrets>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> AppResult<()>;

    /// Parse the raw webhook body into zero or more normalized inbound messages.
    async fn parse_inbound(&self, body: &[u8]) -> AppResult<Vec<InboundMessage>>;

    /// Send a reply back to the platform conversation.
    /// A returned ID proves platform acceptance, not that a recipient saw the message.
    /// An adapter that cannot dispatch must return an explicit error, never Ok(None).
    async fn send_reply(
        &self,
        http: &reqwest::Client,
        credentials: &BotCredentials<'_>,
        conversation_id: &str,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>>;

    /// Edit a previously-sent platform message.
    /// `credentials` are the same as for `send_reply`: token plus managed platform secrets.
    /// `conversation_id` is the platform chat/channel ID already resolved by the handler
    /// (outbound row → parent inbound row → concrete route), never a wildcard.
    /// `platform_message_id` is the upstream ID returned by the original send.
    /// The default returns `ChannelPlatformEditUnsupported`; adapters that override
    /// this method must declare `edit: true` in their outbound capabilities.
    async fn edit_reply(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
        _conversation_id: &str,
        _platform_message_id: &str,
        _edit: &OutboundEdit,
    ) -> AppResult<()> {
        Err(crate::errors::AppError::ChannelPlatformEditUnsupported)
    }

    /// Register a webhook URL with the platform API.
    async fn register_webhook(
        &self,
        http: &reqwest::Client,
        bot_token: &str,
        webhook_url: &str,
        secret: &str,
    ) -> AppResult<()>;

    /// Validate the bot token and retrieve the bot's identity from the platform.
    async fn verify_bot_token(
        &self,
        http: &reqwest::Client,
        credentials: &BotCredentials<'_>,
    ) -> AppResult<BotIdentity>;

    /// Handle a platform-specific verification challenge (e.g. Discord PING,
    /// Lark url_verification). Returns `Some(response)` if this is a challenge
    /// request that should be answered immediately, `None` if it is a regular
    /// message webhook.
    fn handle_challenge(&self, _body: &[u8]) -> Option<serde_json::Value> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_verify_secrets_default_all_none() {
        let secrets = PlatformVerifySecrets::default();
        assert!(secrets.get("app_secret").is_none());
        assert!(secrets.get("verification_token").is_none());
        assert!(secrets.get("encrypt_key").is_none());
    }

    #[test]
    fn platform_verify_secrets_debug_redacts_slack_signing_secret() {
        let secrets = PlatformVerifySecrets::from([("app_secret", "super-secret-slack-value")]);
        let debug_output = format!("{:?}", secrets);
        assert!(
            !debug_output.contains("super-secret-slack-value"),
            "debug output must not contain the raw slack secret"
        );
        assert!(
            debug_output.contains("[REDACTED]"),
            "debug output must show [REDACTED]"
        );
    }

    #[test]
    fn platform_verify_secrets_debug_redacts_lark_verification_token() {
        let secrets = PlatformVerifySecrets::from([("verification_token", "lark-token-value")]);
        let debug_output = format!("{:?}", secrets);
        assert!(!debug_output.contains("lark-token-value"));
        assert!(debug_output.contains("[REDACTED]"));
    }

    #[test]
    fn platform_verify_secrets_debug_redacts_lark_encrypt_key() {
        let secrets = PlatformVerifySecrets::from([("encrypt_key", "encrypt-key-raw")]);
        let debug_output = format!("{:?}", secrets);
        assert!(!debug_output.contains("encrypt-key-raw"));
        assert!(debug_output.contains("[REDACTED]"));
    }

    #[test]
    fn platform_verify_secrets_debug_redacts_all_fields() {
        let secrets = PlatformVerifySecrets::from([
            ("app_secret", "s1"),
            ("verification_token", "s2"),
            ("encrypt_key", "s3"),
        ]);
        let debug_output = format!("{:?}", secrets);
        assert!(!debug_output.contains("s1"));
        assert!(!debug_output.contains("s2"));
        assert!(!debug_output.contains("s3"));
        assert_eq!(
            debug_output.matches("[REDACTED]").count(),
            3,
            "all three secrets should be redacted"
        );
    }

    #[test]
    fn platform_verify_secrets_debug_none_fields_show_none() {
        let secrets = PlatformVerifySecrets::default();
        let debug_output = format!("{:?}", secrets);
        assert!(
            debug_output.contains("None"),
            "None fields should display as None, got: {debug_output}"
        );
        assert!(
            !debug_output.contains("[REDACTED]"),
            "no [REDACTED] when all fields are None"
        );
    }

    #[test]
    fn outbound_reply_serde_roundtrip() {
        let reply = OutboundReply {
            attachments: vec![],
            text: Some("hello".to_string()),
            reply_to_platform_message_id: Some("msg-123".to_string()),
            metadata: Some(serde_json::json!({"parse_mode": "markdown"})),
        };
        let json = serde_json::to_string(&reply).expect("serialize");
        let restored: OutboundReply = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.text.as_deref(), Some("hello"));
        assert_eq!(
            restored.reply_to_platform_message_id.as_deref(),
            Some("msg-123")
        );
        assert!(restored.metadata.is_some());
    }

    #[test]
    fn outbound_reply_serde_roundtrip_with_none_fields() {
        let reply = OutboundReply {
            attachments: vec![],
            text: None,
            reply_to_platform_message_id: None,
            metadata: None,
        };
        let json = serde_json::to_string(&reply).expect("serialize");
        let restored: OutboundReply = serde_json::from_str(&json).expect("deserialize");
        assert!(restored.text.is_none());
        assert!(restored.reply_to_platform_message_id.is_none());
        assert!(restored.metadata.is_none());
    }

    #[test]
    fn inbound_message_serde_roundtrip() {
        let msg = InboundMessage {
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            platform_message_id: "pm-1".to_string(),
            conversation_id: "conv-1".to_string(),
            conversation_type: "private".to_string(),
            sender_platform_id: "user-42".to_string(),
            sender_display_name: Some("Alice".to_string()),
            content_type: "text".to_string(),
            text: Some("hi there".to_string()),
            attachments: vec![],
            reply_to_platform_message_id: None,
            thread_id: None,
            raw_data: serde_json::json!({}),
        };
        let json = serde_json::to_string(&msg).expect("serialize");
        let restored: InboundMessage = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.platform_message_id, "pm-1");
        assert_eq!(restored.conversation_id, "conv-1");
        assert_eq!(restored.text.as_deref(), Some("hi there"));
    }

    #[test]
    fn inbound_attachment_serde_roundtrip() {
        let att = InboundAttachment {
            content_type: "image".to_string(),
            url: "https://cdn.example.com/img.png".to_string(),
            platform_message_id: None,
            file_key: None,
            image_key: None,
            filename: Some("img.png".to_string()),
            mime_type: Some("image/png".to_string()),
            size_bytes: Some(12345),
        };
        let json = serde_json::to_string(&att).expect("serialize");
        let restored: InboundAttachment = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.content_type, "image");
        assert_eq!(restored.url, "https://cdn.example.com/img.png");
        assert_eq!(restored.filename.as_deref(), Some("img.png"));
        assert_eq!(restored.size_bytes, Some(12345));
    }

    #[test]
    fn inbound_message_with_attachments_roundtrip() {
        let msg = InboundMessage {
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            platform_message_id: "pm-2".to_string(),
            conversation_id: "conv-2".to_string(),
            conversation_type: "group".to_string(),
            sender_platform_id: "user-99".to_string(),
            sender_display_name: None,
            content_type: "file".to_string(),
            text: None,
            attachments: vec![InboundAttachment {
                content_type: "file".to_string(),
                url: "https://files.example.com/doc.pdf".to_string(),
                platform_message_id: None,
                file_key: None,
                image_key: None,
                filename: Some("doc.pdf".to_string()),
                mime_type: Some("application/pdf".to_string()),
                size_bytes: Some(999_999),
            }],
            reply_to_platform_message_id: Some("pm-1".to_string()),
            thread_id: Some("thread-abc".to_string()),
            raw_data: serde_json::json!({"event_type": "message"}),
        };
        let json = serde_json::to_string(&msg).expect("serialize");
        let restored: InboundMessage = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.attachments.len(), 1);
        assert_eq!(restored.attachments[0].filename.as_deref(), Some("doc.pdf"));
        assert_eq!(
            restored.reply_to_platform_message_id.as_deref(),
            Some("pm-1")
        );
        assert_eq!(restored.thread_id.as_deref(), Some("thread-abc"));
    }

    #[test]
    fn outbound_edit_serde_roundtrip() {
        let edit = OutboundEdit {
            text: Some("updated text".to_string()),
            metadata: Some(serde_json::json!({"card_id": "c1"})),
        };
        let json = serde_json::to_string(&edit).expect("serialize");
        let restored: OutboundEdit = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.text.as_deref(), Some("updated text"));
        assert!(restored.metadata.is_some());
    }
}

#[cfg(test)]
#[test]
fn verification_secrets_debug_redacts_plaintext() {
    let dummy = "nyx1955-dummy-platform-verify";
    let mut value = PlatformVerifySecrets::default();
    value.insert("app_secret", dummy.to_owned());
    assert!(!format!("{value:?} {value:#?}").contains(dummy));
    assert_eq!(value.get("app_secret"), Some(dummy));
}

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(PlatformVerifySecrets, std::fmt::Display);

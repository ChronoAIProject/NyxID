use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Aliases added to legacy admissions retain version zero.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchIdentity {
    pub version: i32,
    pub keys: Vec<String>,
}

pub const COLLECTION_NAME: &str = "nyxbot_channels";
pub const THREADS_COLLECTION_NAME: &str = "nyxbot_threads";
pub const EVENTS_COLLECTION_NAME: &str = "nyxbot_events";
pub const WATCHES_COLLECTION_NAME: &str = "nyxbot_watches";
pub const LINK_CODE_TTL_HOURS: i64 = 24;

/// Verified native source identity. Absent on all legacy/relay connections.
/// Credentials remain in the bot's existing encrypted credential store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GatewaySource {
    Discord {
        bot_id: String,
    },
    /// Verified identity for a dedicated-app BYO WhatsApp bot. These are
    /// provider identifiers only; access tokens and app secrets never live in
    /// the channel row.
    #[serde(rename = "whatsapp")]
    WhatsApp {
        app_id: String,
        waba_id: String,
        phone_number_id: String,
    },
    /// A newer source remains readable during a rolling deployment, but never executable.
    #[serde(other)]
    Unsupported,
}

/// Negotiated transport metadata, never provider references or message bodies.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayThreadSupport {
    pub supported: bool,
    pub version: Option<u8>,
    pub enabled: bool,
    pub follow_chat_ids: Vec<String>,
    pub excluded_chat_ids: Vec<String>,
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub checked_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayBotMentionSupport {
    pub supported: bool,
    pub enabled: bool,
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub checked_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GatewayIntake {
    pub binding_id: String,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub handed_over_at: Option<DateTime<Utc>>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub last_inbound_at: Option<DateTime<Utc>>,
}

/// Latest failed attempt or confirmed READY observation, ordered across serving instances.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscordAttemptObservation {
    pub binding_id: String,
    pub gateway_channel_id: String,
    pub bot_id: String,
    #[serde(default)]
    pub failure_code: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub at: DateTime<Utc>,
}

/// Last conclusive native Discord connection observation, scoped to the
/// adopted provider binding and remote channel. No upstream prose is retained.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscordConnectionObservation {
    pub binding_id: String,
    pub gateway_channel_id: String,
    pub bot_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub observed_at: DateTime<Utc>,
    pub down: bool,
}

/// A channel bot linked to one of the owner's agents (NyxBot or a
/// specialist). Telegram bots, and bots on platforms whose
/// `nyxbot:gateway-{platform}` feature flag is on for their linking person, are reached
/// through the Agent Event Gateway (`transport = "gateway"`, NyxID is the
/// gateway's `nyxbot` provider); other bots use NyxID's relay directly
/// (`"direct"`).
#[derive(Clone, Serialize, Deserialize)]
pub struct NyxbotChannel {
    /// Notification generation; changes with retirement, relinking or provider rebinding.
    #[serde(default)]
    pub notification_epoch: i64,
    /// Audience-policy generation. Ordinary traffic never increments it.
    #[serde(default)]
    pub execution_policy_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_specialist: Option<super::org_channel::Binding>,
    #[serde(default)]
    pub gateway_source: Option<GatewaySource>,
    /// `preparing` admits provider binding only; `ready` permits native turns.
    #[serde(default)]
    pub gateway_native_phase: Option<String>,
    #[serde(default)]
    pub gateway_native_activation: Option<String>,
    /// Bounded gateway problem code only; never upstream error prose.
    #[serde(default)]
    pub gateway_native_activation_detail: Option<String>,
    /// Fixed management operation that failed; never an upstream path or body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_native_activation_operation: Option<String>,
    #[serde(default)]
    pub gateway_native_delivery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_intake: Option<GatewayIntake>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_discord_connection: Option<DiscordConnectionObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_discord_attempt: Option<DiscordAttemptObservation>,
    #[serde(default)]
    pub gateway_bot_mentions: GatewayBotMentionSupport,
    #[serde(default)]
    pub gateway_threads: GatewayThreadSupport,
    #[serde(default)]
    pub follow_capacity_revision: i64,
    #[serde(default)]
    pub follow_binding_generation: i64,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub channel_bot_id: String,
    /// The organization that owns the channel bot, when it is not the
    /// owner's own bot (`None`: the owner's personal bot). The bot's route
    /// and route key belong to this org; the owner must stay one of its
    /// admins for messages to reach their agent.
    #[serde(default)]
    pub bot_owner_id: Option<String>,
    /// Canonical platform (`telegram-new` is stored as `telegram`).
    pub platform: String,
    pub bot_label: String,
    #[serde(default)]
    pub bot_username: Option<String>,
    /// `gateway` or `direct`.
    pub transport: String,
    /// `pending`, `active`, `failed`, or `disconnected`.
    pub status: String,
    /// Stable code only, never upstream prose.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Route key: the channel route's agent key. Its callback URL points at
    /// the gateway (or NyxID's direct receiver). Never serialized to clients.
    pub route_api_key_id: String,
    #[serde(default)]
    pub route_id: Option<String>,
    /// Gateway only: the channel's agent key, the bearer the gateway uses to
    /// call NyxID as provider and NyxID uses for gateway tools.
    #[serde(default)]
    pub agent_api_key_id: Option<String>,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub agent_key_ciphertext: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secret_context_versions: std::collections::BTreeMap<String, u8>,
    #[serde(default)]
    pub gateway_channel_id: Option<String>,
    #[serde(default)]
    pub gateway_record_id: Option<String>,
    #[serde(default)]
    pub gateway_setup_release_id: Option<String>,
    #[serde(default)]
    pub continuity_from_channel_id: Option<String>,
    #[serde(default)]
    pub continuity_to_channel_id: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub continuity_restored_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub gateway_version: Option<i64>,
    /// Confirmed gateway echo of reply.ack_after_ms=0; absent means unverified.
    #[serde(default)]
    pub gateway_no_progress: bool,
    #[serde(default)]
    pub binding_id: Option<String>,
    /// Gateway only: the group admission last set on the gateway channel
    /// (`all` while one of its chats answers every message); `None` means
    /// `mention_or_reply_to_bot`.
    #[serde(default)]
    pub gateway_groups: Option<String>,
    /// Gateway only, for platforms other than Telegram: the bot's own user ID
    /// there (Lark: its `open_id`), pinned on the gateway source so mentions
    /// of the bot are recognised.
    #[serde(default)]
    pub gateway_bot_id: Option<String>,
    /// When NyxID last tried to move this bot onto the gateway
    /// (its platform's gateway flag is on for the linking person); tried daily.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub gateway_attempted_at: Option<DateTime<Utc>>,
    /// Last claim to return a gateway bot to the relay. Busy or failed moves
    /// retry after ten minutes; Telegram never takes this path.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub relay_attempted_at: Option<DateTime<Utc>>,
    /// While a working bot on NyxID's relay is being moved onto the gateway:
    /// the new gateway agent key, accepted by the provider endpoints before
    /// the swap because the gateway binds its provider while creating the
    /// channel. Cleared by the swap or the rollback.
    #[serde(default)]
    pub pending_agent_api_key_id: Option<String>,
    /// While a move is being built: its new route key (reaped with the
    /// pending agent key if the move never finished).
    #[serde(default)]
    pub pending_route_api_key_id: Option<String>,
    /// When the gateway last refused this bot's platform, so it fell back to
    /// NyxID's relay.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub gateway_fallback_at: Option<DateTime<Utc>>,
    /// Gateway only: after the gateway refused an admission update, the
    /// sweep retries it no sooner than this.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub gateway_groups_retry_at: Option<DateTime<Utc>>,
    /// Platform sender IDs verified as the owner. Only these senders reach the
    /// owner's Full-access NyxBot; everyone else gets a short refusal.
    #[serde(default)]
    pub owner_sender_ids: Vec<String>,
    /// SHA-256 of the one-time link code the owner sends from the chat app.
    #[serde(default)]
    pub link_code_hash: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub link_code_expires_at: Option<DateTime<Utc>>,
    /// The NyxBot chat that connected it, when connected from a chat.
    #[serde(default)]
    pub source_conversation_id: Option<String>,
    /// The agent this bot reaches: the owner's NyxBot (`None` on rows written
    /// before agents existed) or a specialist.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Who may talk to the agent in private chats: `owner` (default: only
    /// the verified owner) or `everyone` (anyone who messages the bot gets
    /// their own thread, as a guest).
    #[serde(default)]
    pub private_chats: Option<String>,
    /// Initial posting permission for new private chats only; absent means off.
    #[serde(default)]
    pub private_chat_posts: Option<bool>,
    /// Whether the chat app's messages reach the agent, judged from the
    /// newest inbound message: `ok` or `failing`; `None` before any message.
    #[serde(default)]
    pub delivery_status: Option<String>,
    /// Stable code of the newest delivery failure (`refused_{status}`,
    /// `undelivered`, `not_received`), never upstream prose.
    #[serde(default)]
    pub delivery_error: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub delivery_failed_at: Option<DateTime<Utc>>,
    /// Creation time of the newest inbound message the check has judged.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub delivery_seen_at: Option<DateTime<Utc>>,
    /// When the sweep last checked this channel (least recent first).
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub delivery_checked_at: Option<DateTime<Utc>>,
    /// When the agent was last told that delivery is failing.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub delivery_notified_at: Option<DateTime<Utc>>,
    /// Recovery bookkeeping for the bounded pre-#2288 org-access repair. These
    /// fields are operational only and are ignored by older replicas.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub org_restore_next_attempt_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub org_restore_attempts: i32,
    /// Rule version that last evaluated this restoration candidate. Older
    /// parked rows are reconsidered once by a newer binary.
    #[serde(default)]
    pub org_restore_rule_version: i32,
    #[serde(default)]
    pub org_restore_last_reason: Option<String>,
    #[serde(default)]
    pub org_restore_claim_id: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub org_restore_lease_until: Option<DateTime<Utc>>,
    /// Set on the newly restored row so the member-facing prompt explains the
    /// fresh verification boundary where members encounter it.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub org_restored_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for NyxbotChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NyxbotChannel")
            .field("id", &self.id)
            .field("platform", &self.platform)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeLanguage {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    Simplified,
    #[serde(rename = "zh-TW")]
    Traditional,
}

/// One chat the bot is in, answered by one agent conversation: each private
/// chat, and each group, channel or topic (shared by its members). Gateway
/// partitions of other senders in a group are also stored here, without a
/// `kind`, so the gateway's conversation registry keeps working.
#[derive(Clone, Serialize, Deserialize)]
pub struct NyxbotThread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_language: Option<NoticeLanguage>,
    #[serde(default)]
    pub execution_policy_revision: i64,
    /// Native bot-message handoffs left until the next admitted human message.
    /// None is an existing chat's one-time initial budget; only atomic updates
    /// in channel_bot_turn_service may spend or refill it.
    #[serde(default)]
    pub native_bot_hops_remaining: Option<i32>,
    #[serde(flatten, default)]
    pub follow: super::channel_thread_follow::ThreadFollow,
    #[serde(rename = "_id")]
    pub id: String,
    pub channel_id: String,
    pub user_id: String,
    /// Private chats: the gateway conversation ID, or a digest of the direct
    /// chat and sender. Groups and channels: `chat_` and a digest of the chat
    /// and topic.
    pub partition: String,
    /// Private chat's relay partition, derived from the verified provider's
    /// chat/sender/topic IDs. Keeps its conversation across transport changes.
    #[serde(default)]
    pub relay_partition: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// `private`, `group` or `channel`; `None` on gateway sender partitions
    /// of a group and on chats that have not spoken since this was added.
    #[serde(default)]
    pub kind: Option<String>,
    /// The group's name, or the person in a private chat. Bounded.
    #[serde(default)]
    pub title: Option<String>,
    /// The platform's chat ID (to post into the chat) and topic, when any.
    #[serde(default)]
    pub platform_chat_id: Option<String>,
    #[serde(default)]
    pub platform_thread_id: Option<String>,
    /// Outbound evidence; never changes partition, conversation or follow keys.
    #[serde(default)]
    pub telegram_topic: Option<super::channel_thread::TelegramTopic>,
    /// The agent this chat reaches instead of the channel's.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Groups and channels: `mention` (default: answer only when mentioned
    /// or replied to) or `all` (answer every message).
    #[serde(default)]
    pub reply_mode: Option<String>,
    /// Groups and channels: `everyone` (any member may talk to the agent, as
    /// a guest) or `owner`. Unset: `everyone` once the owner has talked to the
    /// bot there (`owner_seen`), else `owner`, so a stranger who adds the bot
    /// to their own group gets nothing.
    #[serde(default)]
    pub members: Option<String>,
    #[serde(default)]
    pub owner_seen: bool,
    /// Private chats: the other side is the verified owner.
    #[serde(default)]
    pub owner_chat: bool,
    /// When members were last told the agent answers them only once the
    /// owner has talked to the bot in this group (at most daily).
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub guest_hint_at: Option<DateTime<Utc>>,
    /// The chat's agent may post here without being asked.
    #[serde(default)]
    pub allow_posts: bool,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub last_message_at: Option<DateTime<Utc>>,
    /// Gateway only: the newest sealed event reference, encrypted; used to
    /// gate supplemental-send eligibility while it is unexpired. Opaque, never logged.
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub event_ref_ciphertext: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_ref_context_version: Option<u8>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub event_ref_expires_at: Option<DateTime<Utc>>,
    /// Relay inbound paired with the reference, including bot-originated activity.
    #[serde(default)]
    pub event_ref_relay_message_id: Option<String>,
    /// Digest of the ciphertext and expiry; detects a reference replaced by an old writer.
    #[serde(default)]
    pub event_ref_relay_binding: Option<String>,
    /// Direct only: the newest inbound NyxID message ID, for asynchronous replies.
    #[serde(default)]
    pub last_message_id: Option<String>,
    /// Newest inbound NyxID relay message ID, regardless of transport.
    /// Used by images and unbound supplemental text. Source-bound sends retain
    /// their admitted event's own inbound instead.
    #[serde(default)]
    pub last_relay_message_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for NyxbotThread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NyxbotThread")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Authorized source selectors only. Provider keys stay on ChannelMessage.
#[derive(Clone, Serialize, Deserialize)]
pub struct EventMediaItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<super::assistant_channel_media::MediaOutcome>,
    /// Index into the source row's standalone or embedded attachments.
    pub index: usize,
    /// Selects the embedded attachment list when true.
    pub embedded: bool,
    /// Declared media kind, such as image or file.
    pub kind: String,
    /// Provider-declared size, when known.
    pub size_bytes: Option<u64>,
}
/// Native media admission identity, selectors and interruption notice lifecycle.
#[derive(Clone, Serialize, Deserialize)]
pub struct EventMedia {
    /// Fixed at admission; a later identity change must not recast this media.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guest: bool,
    /// Captured route identity; no credential material is retained here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<MediaAuthority>,
    /// v1 native media identity shared by deliveries of the same provider message.
    pub key: String,
    /// Declared attachment count, including items omitted by the parser's cap.
    pub declared: usize,
    /// Authorized selectors retained from the source message.
    pub items: Vec<EventMediaItem>,
    /// Bot component of the native chat scope for notices across channel rebuilds.
    #[serde(default)]
    pub channel_bot_id: String,
    /// Platform component of the native chat scope for notices across channel rebuilds.
    #[serde(default)]
    pub platform: String,
    /// Provider chat component of the notice scope, stable across channel rebuilds.
    pub platform_chat_id: String,
    /// Set after five minutes without a source binding to a turn or queue.
    #[serde(default)]
    pub interrupted: bool,
    /// Set when the interruption notice is consumed by the next owner turn.
    #[serde(default)]
    pub noted: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct MediaAuthority {
    pub route_api_key_id: String,
    pub route_id: Option<String>,
    pub agent_id: Option<String>,
    pub bot_owner_id: Option<String>,
    pub follow_binding_generation: i64,
}
impl std::fmt::Debug for EventMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventMedia([REDACTED])")
    }
}

/// Gateway turn admission, keyed by binding and idempotency key. Holds the
/// gateway's `event_context` verbatim (encrypted; it carries message text) so
/// `readEventContext` returns exactly what was admitted. TTL-expired.
#[derive(Clone, Serialize, Deserialize)]
pub struct NyxbotEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_answer: Option<super::accepted_answer::AcceptedAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_identity: Option<DispatchIdentity>,
    /// Server-issued ingress association, piggybacked on the source insert.
    /// Retained across queue/replay; never execution authority or a caller ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_request_id: Option<String>,
    /// Trusted presence for every sender; independent of owner-only media claims.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_media_declared: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<EventMedia>,
    /// Atomic native bot budget/source-event claim. Never cleared on retries.
    #[serde(default)]
    pub native_bot_budget_claimed: bool,
    /// Semantic provider request digest for proven no-turn human Busy retries.
    /// Legacy/direct events cannot resume through this optional contract.
    #[serde(default)]
    pub retry_request_sha256: Option<String>,
    /// Present only on turns admitted by the durable-delivery implementation.
    #[serde(default)]
    pub delivery: Option<ChannelTurnDelivery>,
    #[serde(default)]
    pub resolved_thread_id: Option<String>,
    #[serde(default)]
    pub resolved_conversation_id: Option<String>,
    /// SHA-256 namespace of the custom binding and stable source event ID;
    /// ordinary relay events retain their platform event identity.
    #[serde(rename = "_id")]
    pub id: String,
    pub channel_id: String,
    pub user_id: String,
    pub partition: String,
    pub event_id: String,
    /// NyxID relay message anchoring this event, when the gateway activity
    /// originated from NyxID's own relay.
    #[serde(default)]
    pub relay_message_id: Option<String>,
    /// Namespaced source binding for an independent CMA custom event. The
    /// event still uses the approved destination chat row for delivery.
    #[serde(default)]
    pub custom_binding_id: Option<String>,
    #[serde(with = "crate::models::bson_bytes::optional", default)]
    pub event_context_ciphertext: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_context_version: Option<u8>,
    /// `running`, `queued`, `completed`, `failed`, `refused`, or `interrupted`. Queued work is
    /// accepted with its original source before it is bound to an execution turn.
    /// A proven no-turn human Busy attempt may be `retryable`, atomically
    /// claimed as `resuming`.
    /// Relay media events also terminalize as `completed` after intentional silence.
    pub status: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for NyxbotEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NyxbotEvent")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Something the owner is finishing outside the chat that a NyxBot or
/// specialist thread is waiting on. NyxID notices when it completes and wakes
/// that thread, so the user never has to come back and say "done".
/// TTL-expired.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NyxbotWatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_claim: Option<super::assistant_wake::WatchClaim>,
    /// A skill run's step waits on this connect link (#2331): the run's Stop
    /// may retire this continuation, so the legacy wake path publishes it
    /// fenced. Absent on every other watch, which keeps its publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_run_id: Option<String>,
    /// Binds setup origin to the exact hosted request. Legacy writers replacing
    /// a pending watch may leave unknown fields behind; a mismatch is unknown context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_connect_link_id: Option<String>,
    /// Exact live turn that requested setup; server-authored, absent on legacy watches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(default)]
    pub trigger_prefill: Option<TriggerPrefill>,
    /// Consumed transactionally with trigger insertion; the pending watch
    /// still wakes its originating thread once the new trigger is observed.
    #[serde(default)]
    pub trigger_id: Option<String>,
    pub user_id: String,
    /// `channel_bot` (a bot created from a setup link) or `connect_link`
    /// (a hosted service connection).
    pub kind: String,
    /// The thread that is waiting and receives the outcome.
    pub conversation_id: String,
    /// `pending`, `claimed`, `done`, or `failed`.
    pub status: String,
    /// channel_bot: canonical platform (`telegram-new` is stored as `telegram`).
    #[serde(default)]
    pub platform: Option<String>,
    /// channel_bot: the agent the new bot is linked to.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// channel_bot: the bot that was linked.
    #[serde(default)]
    pub channel_bot_id: Option<String>,
    /// connect_link: a ConnectLink; channel_bot: the exact ChannelConnectLink.
    /// Legacy channel_bot watches without this field retain the old creation-window lookup.
    #[serde(default)]
    pub connect_link_id: Option<String>,
    /// Stable code only, never upstream prose.
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub report_to: Option<String>,
    #[serde(default)]
    pub report_provenance: u8,
    /// When the sweep last looked at it: sweeps take the least recently
    /// checked first, so old abandoned watches never starve new ones.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TriggerPrefill {
    pub label: String,
    pub instruction: String,
    pub agent_id: String,
    #[serde(default)]
    pub thread_policy: Option<super::trigger_schedule::ThreadPolicy>,
    #[serde(default)]
    pub confirmation_policy: super::trigger_schedule::ConfirmationPolicy,
}

impl std::fmt::Debug for TriggerPrefill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TriggerPrefill { [REDACTED] }")
    }
}

/// Metadata-only turn delivery barrier. References are encrypted capabilities;
/// neither they nor sender identifiers appear in Debug, logs or audit.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChannelTurnDelivery {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart_owner_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_language: Option<NoticeLanguage>,
    /// Set only by verified original human ingress; legacy events are ineligible.
    #[serde(default)]
    pub execution_owner_verified: bool,
    /// Retain the original encrypted reply capability for source-bound v4 work.
    #[serde(default)]
    pub execution_source_bound: bool,
    /// Absent only on legacy admitted turns; Bot always retains guest authority.
    #[serde(default)]
    pub sender_kind: Option<super::channel_thread::ThreadSenderKind>,
    pub version: i32,
    /// waiting (stream), pending (async), streamed, sending, sent, silent, unknown, refused.
    pub state: String,
    pub origin: super::assistant_conversation::ChannelOrigin,
    pub sender_id: String,
    pub guest: bool,
    pub addressed: bool,
    pub transport: String,
    /// Captured managed route authority for generic queued execution. Legacy
    /// unanchored queued work cannot adopt a replacement route/key.
    #[serde(default)]
    pub source_route_id: Option<String>,
    #[serde(default)]
    pub source_route_api_key_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub stream_deadline: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub checked_at: DateTime<Utc>,
    #[serde(default)]
    pub claim_id: Option<String>,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub target_ciphertext: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_context_version: Option<u8>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub target_expires_at: Option<DateTime<Utc>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct WaitingGuest {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) media_event_ids: Vec<String>,
    #[serde(default)]
    pub(crate) channel_context: Option<crate::models::assistant_conversation::ChannelTurnContext>,
    pub(crate) conversation: String,
    pub(crate) agent: String,
    pub(crate) profile: String,
    pub(crate) text: String,
    pub(crate) note: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) question: Option<String>,
    pub(crate) question_key: Option<String>,
    pub(crate) origin: super::assistant_conversation::ChannelOrigin,
    #[serde(default)]
    pub(crate) reply_channel: Option<super::assistant_conversation::ChannelOrigin>,
}

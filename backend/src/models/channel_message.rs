use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "channel_messages";

/// Completeness of the normalized UTF-8 text at one delivery boundary.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextCompleteness {
    pub original_bytes: usize,
    pub truncated: bool,
}

/// Server-owned reply authority from one authenticated private inbox message.
/// No customer text or bearer credential is retained.
#[derive(Clone, Serialize, Deserialize)]
pub struct MetaMessageAuthority {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    pub generation: i64,
    pub asset_id: String,
    pub sender_id: String,
    pub binding: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub event_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub reply_expires_at: DateTime<Utc>,
}

/// Provider handles and descriptive metadata only; never media bytes or captions.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredAttachment {
    pub content_type: String,
    #[serde(default)]
    pub provider_ref: String,
    pub platform_message_id: Option<String>,
    pub file_key: Option<String>,
    pub image_key: Option<String>,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<u64>,
}
impl std::fmt::Debug for StoredAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoredAttachment([REDACTED])")
    }
}

/// Bounded gateway admission metadata; no upstream IDs, prose or raw body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum CallbackDisposition {
    Accepted,
    Refused { reason: CallbackRefusal },
    Unknown,
}

/// CMA's closed refusal vocabulary (`ingress/admission.rs`). Unknown codes are
/// normalized to an unknown disposition when the callback response is parsed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackRefusal {
    BotSender,
    SystemSender,
    UnknownSender,
    MessageEdit,
    InteractiveActionUnsupported,
    InteractionExpiredOrInvalid,
    SystemEvent,
    ContentUnsupported,
    AttachmentUnsupported,
    SenderDenied,
    ChatDenied,
    GroupDenied,
    GroupNotAddressed,
    AddressingEvidenceUnavailable,
    ThreadEvidenceUnavailable,
    PlatformVerifierUnavailable,
}

/// Admission metadata only. No actor/role names, mentioned IDs, text or raw payloads.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NyxbotAdmission {
    /// A retained source must still find its exact event before a notice can be delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_org_notice: bool,
    pub disposition: String,
    pub bot_mentioned: Option<bool>,
    pub managed_role_mentioned: bool,
    pub broadcast_roles: Option<u16>,
    pub broadcast_everyone_or_here: bool,
    pub address: super::channel_thread::ThreadAddress,
    pub thread_follow_selection: Option<String>,
    pub resolved_thread_id: Option<String>,
    pub turn_id: Option<String>,
}

/// A metadata-only record of a message flowing through the channel bot
/// relay pipeline.
///
/// **Per ADR-013 (NyxID Pure Passthrough) this record does not store message
/// content.** Inbound attachments retain only provider routing handles and
/// descriptive metadata so authorized agents can download ephemeral bytes.
/// The startup migration removes legacy content fields and attachment objects
/// without provider_ref, while retaining the current metadata shape.
///
/// Message *content* now lives exclusively in the downstream agent (Aevatar
/// grain state, or wherever the agent persists its conversation history).
#[derive(Clone, Serialize, Deserialize)]
pub struct ChannelMessage {
    /// Positive provider-authenticated evidence for the stored inbound sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_transport_audience: Option<crate::services::channel_guest_access::AnswerAudience>,
    #[serde(default)]
    pub guest_transport_shared_room_verified: bool,
    /// Original admission for an external guest relay callback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_relay: Option<crate::services::channel_guest_access::GuestTurn>,
    /// Server-observed guest selector outage on this authenticated hosted source.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hosted_guest_selector_unavailable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_completeness: Option<TextCompleteness>,
    /// Private download-name overrides aligned with top-level attachments.
    /// Public callback/history DTOs continue to expose the raw source metadata.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) effective_attachment_filenames: Vec<Option<String>>,
    #[serde(default)]
    pub meta_authority: Option<MetaMessageAuthority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nyxbot_admission: Option<NyxbotAdmission>,
    /// SHA-256 media identity of a suppressed native redelivery (64 hex chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of_media_key: Option<String>,
    /// Verified Telegram control eligibility; absent legacy evidence fails closed.
    #[serde(default)]
    pub original_message: Option<bool>,
    /// Optional normalized thread facts, never an interaction credential.
    #[serde(default)]
    pub thread_context: Option<super::channel_thread::ChannelThreadFacts>,
    #[serde(default)]
    pub activity: Option<super::channel_activity::ActivityMetadata>,
    #[serde(default)]
    pub platform_send: Option<super::channel_delivery::PlatformSendRecord>,
    #[serde(rename = "_id")]
    pub id: String,
    /// The bot that hosts this message's conversation. `None` for messages on
    /// device channels (HTTP Event Gateway, platform = "device").
    #[serde(default)]
    pub channel_bot_id: Option<String>,
    pub conversation_id: String,
    /// The actual platform chat/channel ID (e.g. Telegram chat_id).
    /// Stored separately from the conversation route's platform_conversation_id
    /// because default routes may use a wildcard.
    #[serde(default)]
    pub platform_conversation_id: Option<String>,
    pub user_id: String,
    /// Message direction: "inbound" (platform -> agent) or "outbound" (agent -> platform)
    pub direction: String,
    /// Platform identifier: "telegram", "discord", "lark", "feishu"
    pub platform: String,
    /// Platform-assigned message identifier
    #[serde(default)]
    pub platform_message_id: Option<String>,
    /// Authenticated provider update/event identity used for relay redelivery
    /// fencing. Telegram's update ID is distinct from its message ID because
    /// edited messages retain the latter. This is routing metadata only.
    #[serde(default)]
    pub native_event_id: Option<String>,
    /// Platform-native sender identifier
    #[serde(default)]
    pub sender_platform_id: Option<String>,
    /// Display name of the message sender
    #[serde(default)]
    pub sender_display_name: Option<String>,
    /// Content type: "text", "image", "file", "audio", "video", "unknown"
    pub content_type: String,
    #[serde(default)]
    pub attachments: Vec<StoredAttachment>,
    /// Post resources in document order; never part of the callback/indexed HTTP list.
    #[serde(default)]
    pub embedded_attachments: Vec<StoredAttachment>,
    #[serde(default)]
    pub embedded_attachments_omitted: usize,
    /// Platform-specific routing metadata: Telegram `message_thread_id`,
    /// Discord deferred-interaction token (`interaction:{app}:{token}`),
    /// Lark `thread_id`, etc. **This is routing metadata, not message
    /// content** — it is required to dispatch async replies back to the
    /// correct platform surface (e.g. Discord follow-up webhook for deferred
    /// interactions). Keeping it here is consistent with ADR-013: we only
    /// avoid storing *content*.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// The agent API key that handled this message (set for inbound after routing)
    #[serde(default)]
    pub agent_api_key_id: Option<String>,
    /// Callback delivery status: "pending", "delivered", "failed", "timeout"
    #[serde(default)]
    pub callback_status: Option<String>,
    #[serde(default)]
    pub callback_failure_reason: Option<String>,
    /// HTTP status the callback URL answered with when delivery failed, if
    /// it answered at all. A status code only, never the response body.
    #[serde(default)]
    pub callback_http_status: Option<u16>,
    /// Digest of the original callback, bot identity, addressing and topic evidence for verified Telegram media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_media_callback: Option<String>,
    /// Parsed HTTP 202 admission from the gateway; legacy callbacks omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_disposition: Option<CallbackDisposition>,
    /// Internal message ID this message is a reply to
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    /// Platform message ID of the sent reply (set after outbound delivery)
    #[serde(default)]
    pub platform_reply_message_id: Option<String>,
    /// Inbound only: the platform message ID this message replies to, when
    /// it is a reply (routing metadata, e.g. to tell replies to the bot).
    #[serde(default)]
    pub reply_to_platform_message_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub updated_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for ChannelMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelMessage")
            .field("id", &self.id)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "channel_messages");
    }

    fn make_message() -> ChannelMessage {
        ChannelMessage {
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
            channel_bot_id: Some(uuid::Uuid::new_v4().to_string()),
            conversation_id: uuid::Uuid::new_v4().to_string(),
            platform_conversation_id: Some("chat_789".to_string()),
            user_id: uuid::Uuid::new_v4().to_string(),
            direction: "inbound".to_string(),
            platform: "telegram".to_string(),
            platform_message_id: Some("msg_123".to_string()),
            native_event_id: Some("telegram-update-123".to_string()),
            sender_platform_id: Some("user_456".to_string()),
            sender_display_name: Some("Alice".to_string()),
            content_type: "text".to_string(),
            thread_id: None,
            agent_api_key_id: None,
            callback_status: None,
            callback_failure_reason: None,
            callback_http_status: None,
            telegram_media_callback: None,
            callback_disposition: None,
            reply_to_message_id: None,
            platform_reply_message_id: None,
            reply_to_platform_message_id: None,
            created_at: Utc::now(),
            updated_at: None,
        }
    }

    #[test]
    fn bson_roundtrip() {
        let msg = make_message();
        let doc = bson::to_document(&msg).expect("serialize");
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize");
        assert_eq!(msg.id, restored.id);
        assert_eq!(msg.direction, restored.direction);
        assert_eq!(msg.content_type, restored.content_type);
        assert_eq!(msg.platform_message_id, restored.platform_message_id);
    }

    #[test]
    fn bson_no_content_fields() {
        // ADR-013 compliance: content must never be persisted.
        let msg = make_message();
        let doc = bson::to_document(&msg).expect("serialize");
        assert!(!doc.contains_key("text"));
        assert!(doc.get_array("attachments").unwrap().is_empty());
        assert!(!doc.contains_key("raw_platform_data"));
        assert!(!doc.contains_key("body"));
        assert!(!doc.contains_key("content"));
    }

    #[test]
    fn bson_roundtrip_with_callback_status() {
        let mut msg = make_message();
        msg.callback_status = Some("delivered".to_string());
        msg.agent_api_key_id = Some(uuid::Uuid::new_v4().to_string());
        msg.reply_to_message_id = Some(uuid::Uuid::new_v4().to_string());
        msg.platform_reply_message_id = Some("platform_msg_789".to_string());
        let doc = bson::to_document(&msg).expect("serialize");
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.callback_status.as_deref(), Some("delivered"));
        assert!(restored.agent_api_key_id.is_some());
        assert!(restored.reply_to_message_id.is_some());
        assert_eq!(
            restored.platform_reply_message_id.as_deref(),
            Some("platform_msg_789")
        );
        assert!(restored.updated_at.is_none());
    }

    #[test]
    fn bson_required_fields_present() {
        let msg = make_message();
        let doc = bson::to_document(&msg).expect("serialize");
        assert!(doc.contains_key("_id"));
        assert!(doc.contains_key("channel_bot_id"));
        assert!(doc.contains_key("conversation_id"));
        assert!(doc.contains_key("user_id"));
        assert!(doc.contains_key("direction"));
        assert!(doc.contains_key("platform"));
        assert!(doc.contains_key("content_type"));
        assert!(doc.contains_key("created_at"));
    }

    #[test]
    fn bson_backward_compat_missing_optional_fields() {
        let msg = make_message();
        let mut doc = bson::to_document(&msg).expect("serialize");
        doc.remove("platform_message_id");
        doc.remove("sender_platform_id");
        doc.remove("sender_display_name");
        doc.remove("agent_api_key_id");
        doc.remove("callback_status");
        doc.remove("reply_to_message_id");
        doc.remove("platform_reply_message_id");
        doc.remove("updated_at");
        doc.remove("attachments");
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize");
        assert!(restored.nyxbot_admission.is_none());
        assert_eq!(restored.platform_message_id, None);
        assert_eq!(restored.callback_status, None);
        assert_eq!(restored.updated_at, None);
        assert!(restored.attachments.is_empty());
    }

    #[test]
    fn bson_roundtrip_with_updated_at() {
        let mut msg = make_message();
        msg.updated_at = Some(Utc::now());
        let doc = bson::to_document(&msg).expect("serialize");
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize");
        assert_eq!(
            restored.updated_at.map(|ts| ts.timestamp_millis()),
            msg.updated_at.map(|ts| ts.timestamp_millis())
        );
    }

    #[test]
    fn bson_roundtrip_device_message() {
        // Device events persist a ChannelMessage with no backing bot.
        let mut msg = make_message();
        msg.channel_bot_id = None;
        msg.platform = "device".to_string();
        msg.sender_platform_id = Some("camera-analyzer".to_string());
        let doc = bson::to_document(&msg).expect("serialize");
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.channel_bot_id, None);
        assert_eq!(restored.platform, "device");
    }

    #[test]
    fn bson_missing_channel_bot_id_defaults_to_none() {
        let msg = make_message();
        let mut doc = bson::to_document(&msg).expect("serialize");
        doc.remove("channel_bot_id");
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.channel_bot_id, None);
    }

    #[test]
    fn legacy_documents_with_content_fields_still_deserialize() {
        // Pre-ADR-013 documents stored text/attachments/raw_platform_data.
        // Removing those fields from the struct must not break deserialization
        // of existing rows — serde drops unknown fields by default.
        let msg = make_message();
        let mut doc = bson::to_document(&msg).expect("serialize");
        doc.insert("text", "legacy message body");
        doc.insert(
            "attachments",
            bson::to_bson(&vec![bson::doc! {
                "content_type": "image",
                "url": "https://example.com/legacy.jpg",
            }])
            .unwrap(),
        );
        doc.insert("raw_platform_data", bson::doc! { "update_id": 42 });
        let restored: ChannelMessage = bson::from_document(doc).expect("deserialize legacy doc");
        assert_eq!(restored.id, msg.id);
    }
}

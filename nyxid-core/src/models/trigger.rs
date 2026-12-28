use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::trigger_schedule::{
    DeliverTo, OverlapPolicy, ScheduleSpec, ScheduleState, ThreadPolicy, TriggerSource,
};
use crate::redaction::RedactedLen;

pub const COLLECTION_NAME: &str = "triggers";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriggerStatus {
    Active,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriggerTokenLocation {
    Bearer,
    Query,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TriggerVerification {
    /// No ingress. Older replicas fail closed on this unknown variant.
    Schedule,
    Token {
        location: TriggerTokenLocation,
    },
    HmacSha256 {
        header_name: String,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TriggerDelivery {
    Webhook {
        url: String,
    },
    Agent {
        conversation_id: String,
    },
    Notification,
    Assistant {
        #[serde(default)]
        confirmation_policy: super::trigger_schedule::ConfirmationPolicy,
        agent_id: String,
        #[serde(default)]
        thread_policy: Option<ThreadPolicy>,
        instruction: String,
        #[serde(default)]
        deliver_to: DeliverTo,
    },
}

impl fmt::Debug for TriggerDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Webhook { url } => f
                .debug_struct("Webhook")
                .field("url", &RedactedLen(url.len()))
                .finish(),
            Self::Agent { conversation_id } => f
                .debug_struct("Agent")
                .field("conversation_id", conversation_id)
                .finish(),
            Self::Notification => f.write_str("Notification"),
            Self::Assistant {
                agent_id,
                thread_policy,
                instruction,
                ..
            } => f
                .debug_struct("Assistant")
                .field("agent_id", agent_id)
                .field("thread_policy", thread_policy)
                .field("instruction", &RedactedLen(instruction.len()))
                .finish_non_exhaustive(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantTargetOwner {
    #[serde(default)]
    pub eligibility_revision: i64,
    pub agent_id: String,
    pub owner_id: String,
}

/// Server-only binding. Never deserialize a reminder from a management DTO.
#[derive(Clone, Serialize, Deserialize)]
pub struct ReminderChat {
    pub origin: super::assistant_conversation::ChannelOrigin,
    pub chat_id: String,
    pub audience: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Reminder {
    pub agent_id: String,
    pub thread_id: String,
    pub text: String,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub channel: Option<ReminderChat>,
    #[serde(default)]
    pub member_use: super::org_membership::MemberUse,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Trigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<Box<Reminder>>,
    /// Owner resolved at target selection. Absent on legacy assistant deliveries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_target_owner: Option<AssistantTargetOwner>,
    #[serde(default)]
    pub secret_context_versions: std::collections::BTreeMap<String, u8>,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub label: String,
    #[serde(default)]
    pub user_service_id: Option<String>,
    pub status: TriggerStatus,
    #[serde(default)]
    pub source: TriggerSource,
    #[serde(default)]
    pub setup_watch_id: Option<String>,
    #[serde(default)]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub schedule_state: ScheduleState,
    #[serde(default)]
    pub overlap: OverlapPolicy,
    /// Required for rolling readers. Schedules use `schedule:<uuid>`, which
    /// cannot equal a SHA-256 hex digest. Ingress rejects schedule rows before
    /// comparing any inbound token with this field.
    pub secret_hash: String,
    pub verification: TriggerVerification,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub verification_secret_encrypted: Option<Vec<u8>>,
    pub delivery: TriggerDelivery,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub delivery_secret_encrypted: Option<Vec<u8>>,
    #[serde(default)]
    pub delivery_key_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl fmt::Debug for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Trigger")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("label", &self.label)
            .field("user_service_id", &self.user_service_id)
            .field("status", &self.status)
            .field("secret_hash", &RedactedLen(self.secret_hash.len()))
            .field("verification", &self.verification)
            .field(
                "verification_secret_encrypted",
                &self
                    .verification_secret_encrypted
                    .as_ref()
                    .map(|value| RedactedLen(value.len())),
            )
            .field("delivery", &self.delivery)
            .field(
                "delivery_secret_encrypted",
                &self
                    .delivery_secret_encrypted
                    .as_ref()
                    .map(|value| RedactedLen(value.len())),
            )
            .field("delivery_key_id", &self.delivery_key_id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bson_roundtrip_and_debug_redaction() {
        let now = Utc::now();
        let trigger = Trigger {
            reminder: None,
            assistant_target_owner: None,
            secret_context_versions: Default::default(),
            source: Default::default(),
            setup_watch_id: None,
            schedule: None,
            schedule_state: Default::default(),
            overlap: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            label: "Build completed".to_string(),
            user_service_id: None,
            status: TriggerStatus::Active,
            secret_hash: "ab".repeat(32),
            verification: TriggerVerification::HmacSha256 {
                header_name: "X-Hub-Signature-256".to_string(),
            },
            verification_secret_encrypted: Some(vec![1, 2, 3]),
            delivery: TriggerDelivery::Notification,
            delivery_secret_encrypted: None,
            delivery_key_id: None,
            created_at: now,
            updated_at: now,
        };
        let restored: Trigger =
            bson::from_document(bson::to_document(&trigger).expect("serialize trigger"))
                .expect("deserialize trigger");
        assert_eq!(restored.verification, trigger.verification);
        let debug = format!("{trigger:?}");
        assert!(!debug.contains(&trigger.secret_hash));
        assert!(!debug.contains("[1, 2, 3]"));
    }

    #[test]
    fn webhook_delivery_debug_redacts_target_url() {
        let delivery = TriggerDelivery::Webhook {
            url: "https://receiver.example.test/hooks/private-path".to_string(),
        };
        let debug = format!("{delivery:?}");
        assert!(!debug.contains("receiver.example.test"));
        assert!(debug.contains("redacted"));
    }
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    #[derive(Deserialize)]
    #[serde(tag = "mode", rename_all = "snake_case")]
    enum OldVerification {
        Token {
            #[serde(rename = "location")]
            _location: TriggerTokenLocation,
        },
        HmacSha256 {
            #[serde(rename = "header_name")]
            _header_name: String,
        },
    }
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum OldDelivery {
        Webhook {
            #[serde(rename = "url")]
            _url: String,
        },
        Agent {
            #[serde(rename = "conversation_id")]
            _conversation_id: String,
        },
        Notification,
    }
    #[test]
    fn old_documents_default_to_webhook_and_old_replicas_fail_closed() {
        let now = bson::DateTime::now();
        let row = bson::doc! {"_id":"legacy","user_id":"owner","label":"Legacy event","status":"active","secret_hash":"test","verification":{"mode":"token","location":"bearer"},"delivery":{"type":"notification"},"created_at":now,"updated_at":now};
        let trigger: Trigger = bson::from_document(row).unwrap();
        assert_eq!(trigger.source, TriggerSource::Webhook);
        assert!(trigger.schedule.is_none());
        assert_eq!(trigger.overlap, OverlapPolicy::Skip);
        assert!(
            bson::from_bson::<OldVerification>(
                bson::to_bson(&TriggerVerification::Schedule).unwrap()
            )
            .is_err()
        );
        assert!(
            bson::from_bson::<OldVerification>(bson::to_bson(&trigger.verification).unwrap())
                .is_ok()
        );
        let assistant = TriggerDelivery::Assistant {
            confirmation_policy: Default::default(),
            agent_id: "agent".into(),
            thread_policy: None,
            instruction: "Private instruction".into(),
            deliver_to: DeliverTo::Thread,
        };
        assert!(bson::from_bson::<OldDelivery>(bson::to_bson(&assistant).unwrap()).is_err());
        assert!(!format!("{assistant:?}").contains("Private instruction"));
    }
}

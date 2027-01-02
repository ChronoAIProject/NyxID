//! One mutable decision pointer and immutable, separately sealed proposal versions.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "workspace_proposals";

#[derive(Serialize, Deserialize, Clone)]
pub struct Proposal {
    #[serde(rename = "_id")]
    pub id: String,
    pub proposal_id: String,
    pub user_id: String,
    pub conversation_id: String,
    pub turn_id: String,
    pub phase: String,
    pub generation: i64,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<bson::Binary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed: Vec<i32>,
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub approved_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
    /// The immutable digest still covers the original expiry when TTL is extended.
    #[serde(
        default,
        with = "super::bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub draft_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation: Option<Creation>,
    /// Keyed by immutable step marker. Older replicas replace creation on wake.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub write_attempts: std::collections::BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconnect: Option<Reconnect>,
    /// Present only on the pending or reviewed head of a connected app plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_plan: Option<String>,
    /// Allows list and pending views to hide gated drafts without opening their text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_template: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cma: Option<CmaSetup>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct CmaSetup {
    pub workspace: String,
    pub operation: Option<String>,
    /// A successful receipt is durable before checking its parent or the journal.
    pub agent: Option<String>,
    /// Display only. A failed operation may still have created this agent.
    pub failed_agent: Option<String>,
    /// CMA requested sign-in before admission. Consumed on the next dispatch.
    #[serde(default)]
    pub credential_retry: bool,
    /// Hash of the app, deployment and exact slug-to-connection mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_stamp: Option<String>,
    /// Bound under the live lease when this job acquires a new Sandbox slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_generation: Option<i64>,
    pub reviewed_facts: Option<String>,
    pub reviewed_connects: Option<bool>,
    pub reviewed_choice: Option<String>,
    pub grant_version: Option<i64>,
    pub parent: Option<String>,
    pub phase: Option<String>,
    pub action: Option<String>,
    pub finished: Option<bson::DateTime>,
    pub spent: Option<bson::Document>,
    pub review: Option<String>,
    pub grant: Option<String>,
    pub expiry: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Reconnect {
    pub session_id: String,
    pub share_id: String,
    pub generation: i64,
    pub due_at: bson::DateTime,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Creation {
    pub nonce: String,
    pub session_id: String,
    pub start_goal: bool,
    pub steps: Vec<Step>,
    pub epoch: i64,
    pub due_at: bson::DateTime,
    pub paused: bool,
    /// Terminal jobs leave the pending index, including owner stops.
    pub complete: bool,
    #[serde(default)]
    pub stopped: bool,
    pub notified: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Step {
    pub kind: String,
    pub index: Option<i32>,
    pub key: String,
    pub attempted_at: Option<bson::DateTime>,
    /// The claim that received a definite refusal of the appointment write.
    /// A worker from an older release may retry without clearing this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appointment_refused_epoch: Option<i64>,
    /// Pin the request shape before the first dispatch. A legacy step
    /// must keep sending exactly the same bytes under its original key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_external_id: bool,
    pub revision: Option<i64>,
    pub result: Option<String>,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<StepRetry>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StepRetry {
    pub deadline: bson::DateTime,
    pub due_at: bson::DateTime,
    pub delay_seconds: i64,
}

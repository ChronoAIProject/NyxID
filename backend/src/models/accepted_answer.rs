//! The original CMA command, retained on the event across delivery ownership changes.
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerIdentity {
    pub channel_id: String,
    pub binding_id: String,
    pub event_id: String,
    pub response_id: String,
    pub item_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AcceptedAnswer {
    pub answer: AnswerIdentity,
    pub agent_key_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

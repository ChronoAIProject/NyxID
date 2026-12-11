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

impl AcceptedAnswer {
    pub fn matches_channel(&self, channel: &super::nyxbot_channel::NyxbotChannel) -> bool {
        channel.status == "active"
            && channel.transport == "gateway"
            && channel.gateway_setup_release_id.is_none()
            && channel.pending_agent_api_key_id.is_none()
            && channel.gateway_channel_id.as_ref() == Some(&self.answer.channel_id)
            && channel.binding_id.as_ref() == Some(&self.answer.binding_id)
            && channel.agent_api_key_id.as_ref() == Some(&self.agent_key_id)
    }
}

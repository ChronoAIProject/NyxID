use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "workspace_requests";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Waiting,
    Sending,
    Sent,
    Failed,
    Declined,
    Expired,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Approval {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub client: String,
    pub key: String,
    pub digest: String,
    pub state: State,
    pub generation: i64,
    pub epoch: i64,
    pub sealed: bson::Binary,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<bson::DateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_until: Option<bson::DateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge_at: Option<bson::DateTime>,
}

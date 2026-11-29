//! One owner's reviewed resources and the durable Lark Drive upload outcome.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "zoho_lark_transfers";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferScope {
    pub source_connection_id: String,
    pub account_id: String,
    pub folder_id: String,
    pub message_id: String,
    pub attachment_id: String,
    pub destination_connection_id: String,
    pub destination_folder_token: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Preview {
    pub filename: String,
    pub size: usize,
    pub source_binding: String,
    pub destination_binding: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Reviewed,
    Preparing,
    Dispatching,
    Succeeded,
    Uncertain,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Transfer {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub scope_key: String,
    pub scope: TransferScope,
    pub review: Preview,
    pub confirmation: String,
    pub state: TransferState,
    pub attempt: Option<String>,
    pub file_token: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub deadline_at: DateTime<Utc>,
}

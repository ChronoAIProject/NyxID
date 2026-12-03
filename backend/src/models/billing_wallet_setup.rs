use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "billing_wallet_setups";

/// Recoverable setup metadata; provider dispatch receipts belong to the existing
/// provisioning lease, never to this queue.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BillingWalletSetup {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub attempts: i64,
    pub failure: Option<SetupFailure>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub next_attempt_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupFailure {
    ProviderUnavailable,
    SetupFailed,
}

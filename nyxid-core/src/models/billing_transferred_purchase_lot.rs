use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::credits::Credits;

pub const COLLECTION_NAME: &str = "billing_transferred_purchase_lots";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BillingTransferredPurchaseLot {
    #[serde(rename = "_id")]
    pub id: String,
    pub transfer_id: String,
    pub owner_id: String,
    pub source_owner_id: String,
    pub source_lago_purchase_txn_id: String,
    pub dest_lago_txn_id: String,
    pub lago_wallet_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub original_settled_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
    #[serde(with = "super::credits::whole")]
    pub amount: Credits,
    #[serde(default, with = "super::credits::whole")]
    pub expired_credits: Credits,
    #[serde(default)]
    pub expiry_void_transaction_id: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub credits_expired_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub expiry_blocked_reason: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub expiry_blocked_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

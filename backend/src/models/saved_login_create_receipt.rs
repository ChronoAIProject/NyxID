use bson::DateTime;
use serde::{Deserialize, Serialize};

pub(crate) const COLLECTION_NAME: &str = "saved_login_create_receipts";

#[derive(Deserialize, Serialize)]
pub(crate) struct SavedLoginCreateReceipt {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub actor_user_id: String,
    pub request_id: String,
    pub login_id: String,
    pub fingerprint_version: u8,
    pub fingerprint: String,
    pub retry_until: DateTime,
    pub purge_after: DateTime,
}

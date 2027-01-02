use super::{
    billing_target::BillingServiceScope, credit_service_limit::CreditServiceLimit, credits::Credits,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const COLLECTION_NAME: &str = "credit_offers";
pub const CLAIMS_COLLECTION_NAME: &str = "credit_offer_claims";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OfferState {
    Draft,
    Active,
    Paused,
    Ended,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OfferAudience {
    Both,
    After,
    Before,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub enum OfferExpiry {
    At {
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        at: DateTime<Utc>,
    },
    Days {
        days: u16,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreditOffer {
    #[serde(rename = "_id")]
    pub id: String,
    pub version: i64,
    pub state: OfferState,
    pub count: i64,
    pub created_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    pub request_hash: String,
    pub title: String,
    #[serde(with = "crate::models::credits::whole")]
    pub amount: Credits,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub starts_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub ends_at: DateTime<Utc>,
    pub expiry: OfferExpiry,
    pub audience: OfferAudience,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub join_at: DateTime<Utc>,
    pub max_claims: i64,
    pub scope: BillingServiceScope,
    pub service_limits: Vec<CreditServiceLimit>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreditOfferClaim {
    #[serde(rename = "_id")]
    pub id: String,
    pub offer_id: String,
    pub user_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub claimed_at: DateTime<Utc>,
}

use crate::models::credits::{Credits, CreditsError};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::billing_target::{BillingServiceScope, BillingTargetKind};

pub const COLLECTION_NAME: &str = "credit_grants";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CreditGrantStatus {
    Active,
    Consumed,
    Expired,
    Revoked,
}

crate::exact_credit_model! {
    [
        ("reserved", "reserved_micros"),
        ("consume", "consume_micros"),
    ]
    #[derive(Clone, Debug, Serialize, PartialEq, Eq)]
    pub struct CreditGrantSettlementLock {
        pub operation_id: String,
        #[serde(default)]
        pub service_limit_key: Option<String>,
        pub usage_row_id: String,
        #[serde(with = "crate::models::credits::whole")]
        #[serde(rename = "reserved", alias = "reserved_micros")]
        pub reserved: Credits,
        #[serde(with = "crate::models::credits::whole")]
        #[serde(rename = "consume", alias = "consume_micros")]
        pub consume: Credits,
        pub applied: bool,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub updated_at: DateTime<Utc>,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreditGrantScheduleOrigin {
    pub schedule_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub period_start: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreditGrantRefillOrigin {
    pub refill_id: String,
    pub base_grant_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreditGrantTransferOrigin {
    pub transfer_id: String,
    pub source_grant_id: String,
    pub donor_user_id: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub transferred_at: DateTime<Utc>,
}

crate::exact_credit_model! {
    [
        ("amount", "amount_micros"),
        ("remaining", "remaining_micros"),
        ("reserved", "reserved_micros"),
        ("terminal_amount", "terminal_amount_micros"),
    ]
    #[derive(Clone, Debug, Serialize, PartialEq, Eq)]
    pub struct CreditGrant {
        #[serde(rename = "_id")]
        pub id: String,
        /// Groups the per-recipient rows created by one admin request.
        pub batch_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub schedule_origin: Option<CreditGrantScheduleOrigin>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub offer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub refill_origin: Option<CreditGrantRefillOrigin>,
        #[serde(default, skip_serializing_if = "crate::models::credit_refill::zero")]
        pub refill_seq: i64,
        pub recipient_user_id: String,
        #[serde(default)]
        pub allow_org_transfer: bool,
        #[serde(default)]
        pub transfer_origin: Option<CreditGrantTransferOrigin>,
        #[serde(default, with = "crate::models::credits::whole")]
        pub transferred_out: Credits,
        pub target_kind: BillingTargetKind,
        #[serde(default)]
        pub target_org_ids: Vec<String>,
        #[serde(default)]
        pub target_group_ids: Vec<String>,
        pub amount_credits: i64,
        /// Exact credits. The Rust suffix is retained for legacy adapters; BSON
        /// Decimal128 values always denote credits, legacy integers denote micros.
        #[serde(with = "crate::models::credits::whole")]
        #[serde(rename = "amount", alias = "amount_micros")]
        pub amount: Credits,
        #[serde(with = "crate::models::credits::whole")]
        #[serde(rename = "remaining", alias = "remaining_micros")]
        pub remaining: Credits,
        #[serde(default)]
        #[serde(with = "crate::models::credits::whole")]
        #[serde(rename = "reserved", alias = "reserved_micros")]
        pub reserved: Credits,
        pub scope: BillingServiceScope,
        #[serde(default)]
        pub service_limits: Vec<crate::models::credit_service_limit::CreditServiceLimit>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub expires_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
        pub granted_by: String,
        pub status: CreditGrantStatus,
        /// Set only after the corresponding `grant_issued` ledger entry is
        /// durable. Pending grants are not spendable until reconciliation closes
        /// this crash window.
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub issued_ledgered_at: Option<DateTime<Utc>>,
        /// Set after the terminal `grant_expired` or `grant_revoked` entry is
        /// durable. Consumed grants are journaled per usage settlement instead.
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub terminal_ledgered_at: Option<DateTime<Utc>>,
        /// Unspent amount removed by expiry or revocation. Retained so recovery
        /// can reconstruct the exact terminal ledger movement after the spendable
        /// balance has been zeroed.
        #[serde(default)]
        #[serde(with = "crate::models::credits::whole")]
        #[serde(rename = "terminal_amount", alias = "terminal_amount_micros")]
        pub terminal_amount: Credits,
        /// Usage reversed after the allocation stopped accepting returns.
        /// Separate from the original terminal movement used by recovery.
        #[serde(default, with = "crate::models::credits::whole", skip_serializing_if = "is_zero")]
        pub written_off_returns: Credits,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub active_settlement: Option<CreditGrantSettlementLock>,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub created_at: DateTime<Utc>,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub updated_at: DateTime<Utc>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub consumed_at: Option<DateTime<Utc>>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub expired_at: Option<DateTime<Utc>>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub revoked_at: Option<DateTime<Utc>>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub revoke_requested_at: Option<DateTime<Utc>>,
        #[serde(default)]
        pub revoke_requested_by: Option<String>,
    }
}

fn is_zero(value: &Credits) -> bool {
    *value == Credits::ZERO
}

impl CreditGrant {
    pub fn net_consumption(&self) -> Result<Credits, CreditsError> {
        self.amount
            .checked_sub(self.remaining)?
            .checked_sub(self.transferred_out)?
            .checked_sub(self.terminal_amount)?
            .checked_sub(self.written_off_returns)
    }
}

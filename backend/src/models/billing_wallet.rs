use crate::models::credits::Credits;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const COLLECTION_NAME: &str = "billing_wallet";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    Prepaid,
    Subscription,
    Hybrid,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CollectionState {
    Good,
    PastDue,
    Suspended,
}

crate::exact_credit_model! {
    [
        ("amount", "amount_micros"),
    ]
    #[derive(Clone, Debug, Serialize, ToSchema, PartialEq, Eq)]
    pub struct PurchasedCreditExpiryItem {
        pub lago_purchase_transaction_id: String,
        pub reference_id: String,
        #[serde(default)]
        pub transferred_lot_id: Option<String>,
        #[serde(with = "crate::models::credits::whole")]
        pub amount: Credits,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub settled_at: DateTime<Utc>,
    }
}

crate::exact_credit_model! {
    [
        ("amount", "amount_micros"),
    ]
    /// Durable crash bridge for one Lago purchased-credit expiry debit.
    ///
    /// This stays embedded on the wallet until the provider debit, exact balance,
    /// top-up history, and billing-ledger entries have all been reconciled.
    #[derive(Clone, Debug, Serialize, ToSchema, PartialEq, Eq)]
    pub struct PurchasedCreditExpiryOperation {
        pub operation_id: String,
        #[serde(default)]
        pub provider_targeted: bool,
        pub processing_token: String,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub lease_until: DateTime<Utc>,
        #[serde(with = "crate::models::credits::whole")]
        pub amount: Credits,
        pub items: Vec<PurchasedCreditExpiryItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lago_void_transaction_id: Option<String>,
        /// Last attempted POST; uncertain dispatches wait 24h before retry.
        #[serde(default)]
        pub dispatch_attempts: i64,
        /// Upgraded workers release this lease while the legacy deadline still
        /// prevents old binaries from retrying an uncertain provider request.
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub processing_lease_until: Option<DateTime<Utc>>,
        #[serde(default)]
        pub processing_lease_token: Option<String>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub dispatch_started_at: Option<DateTime<Utc>>,
        #[serde(default, with = "crate::models::bson_datetime::optional")]
        pub unresolved_reported_at: Option<DateTime<Utc>>,
        #[serde(default)]
        pub wallet_balance_applied: bool,
        /// History totals and this marker commit together while the operation is
        /// still owned by its processing token.
        #[serde(default)]
        pub history_applied: bool,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub created_at: DateTime<Utc>,
        #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
        pub updated_at: DateTime<Utc>,
    }
}

/// An explicitly enrolled wallet starts a dedicated Stripe-funded billing period.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct StripeWalletEnrollment {
    pub stripe_account_id: String,
    #[serde(default)]
    pub livemode: bool,
    pub stripe_customer_id: String,
    pub lago_wallet_id: String,
    pub lago_subscription_id: String,
    pub plan_code: String,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub usage_verified_until: Option<DateTime<Utc>>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub activated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reversal_holds: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct WalletTransferLock {
    pub transfer_id: String,
    #[serde(with = "super::credits::whole")]
    pub amount: Credits,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct BillingWallet {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub lago_customer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lago_wallet_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lago_subscription_id: Option<String>,
    pub plan_kind: PlanKind,
    /// Provider-read fence; local reservation/settlement counters are separate.
    #[serde(default)]
    pub snapshot_generation: i64,
    /// Orders owner tax invalidation independently of balance snapshots.
    #[serde(default)]
    pub tax_generation: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(ignore)]
    pub stripe_enrollment: Option<StripeWalletEnrollment>,
    /// A real write conflict for cold/changed-plan tax publication.
    #[serde(default)]
    #[schema(ignore)]
    pub tax_guard_token: Option<String>,
    #[serde(default)]
    #[serde(with = "crate::models::credits::whole")]
    pub balance_credits: Credits,
    #[serde(default)]
    #[serde(with = "crate::models::credits::whole")]
    pub reserved_credits: Credits,
    #[serde(default)]
    #[serde(with = "crate::models::credits::whole")]
    pub pending_lago_debits: Credits,
    /// Exact hold while an external expiry debit is in
    /// flight. The exact credit balance is read back from Lago before
    /// this hold is released.
    #[serde(default)]
    #[serde(with = "crate::models::credits::whole")]
    pub pending_topup_expiry_credits: Credits,
    #[serde(default, with = "super::credits::whole")]
    pub pending_transfer_out_credits: Credits,
    #[serde(default)]
    #[schema(ignore)]
    pub active_wallet_transfer: Option<WalletTransferLock>,
    #[serde(default)]
    pub has_payment_instrument: bool,
    #[serde(default)]
    #[serde(with = "crate::models::credits::whole")]
    pub overdraft_cap_credits: Credits,
    #[serde(default)]
    pub suspended: bool,
    pub collection_state: CollectionState,
    /// Fairness cursor for the bounded purchased-credit expiry sweep.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub topup_expiry_checked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(ignore)]
    pub active_topup_expiry: Option<PurchasedCreditExpiryOperation>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub balance_synced_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl BillingWallet {
    pub fn available_credits(&self) -> Result<Credits, crate::models::credits::CreditsError> {
        self.balance_credits
            .checked_sub(self.reserved_credits)?
            .checked_sub(self.pending_lago_debits)?
            .checked_sub(self.pending_topup_expiry_credits)?
            .checked_sub(self.pending_transfer_out_credits)
    }

    pub fn available_with_overdraft_credits(
        &self,
    ) -> Result<Credits, crate::models::credits::CreditsError> {
        self.balance_credits
            .checked_add(self.overdraft_cap_credits)?
            .checked_sub(self.reserved_credits)?
            .checked_sub(self.pending_lago_debits)?
            .checked_sub(self.pending_topup_expiry_credits)?
            .checked_sub(self.pending_transfer_out_credits)
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended || self.collection_state == CollectionState::Suspended
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::{BillingWallet, CollectionState, PlanKind};

    #[test]
    fn available_balance_subtracts_holds_and_pending_debits() {
        let now = Utc::now();
        let wallet = BillingWallet {
            snapshot_generation: 0,
            tax_generation: 0,
            stripe_enrollment: None,
            tax_guard_token: None,
            id: "wallet-1".to_string(),
            owner_id: "owner-1".to_string(),
            lago_customer_id: "owner-1".to_string(),
            lago_wallet_id: Some("lago-wallet-1".to_string()),
            lago_subscription_id: None,
            plan_kind: PlanKind::Prepaid,
            balance_credits: crate::models::credits::Credits::from_whole(100),
            reserved_credits: crate::models::credits::Credits::from_whole(30),
            pending_lago_debits: crate::models::credits::Credits::from_whole(25),
            pending_topup_expiry_credits: crate::models::credits::Credits::from_whole(5),
            pending_transfer_out_credits: crate::models::credits::Credits::ZERO,
            active_wallet_transfer: None,
            has_payment_instrument: false,
            overdraft_cap_credits: crate::models::credits::Credits::from_whole(0),
            suspended: false,
            collection_state: CollectionState::Good,
            topup_expiry_checked_at: None,
            active_topup_expiry: None,
            balance_synced_at: now,
            created_at: now,
            updated_at: now,
        };

        assert_eq!(
            wallet.available_credits().unwrap(),
            crate::models::credits::Credits::from_whole(40)
        );
    }
}

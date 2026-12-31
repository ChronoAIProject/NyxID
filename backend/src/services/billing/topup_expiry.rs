use super::lago_client::{
    DispatchWindow, LagoApi, LagoWalletTransaction, ProviderDispatch,
    purchased_credit_expiry_transaction_name,
};
use super::recovery_batch::{self, Failures};
use crate::errors::{AppError, AppResult};
use crate::models::billing_topup_session::{
    BillingTopUpSession, COLLECTION_NAME as BILLING_TOPUP_SESSIONS,
};
use crate::models::billing_transferred_purchase_lot::{
    BillingTransferredPurchaseLot, COLLECTION_NAME as PURCHASE_LOTS,
};
use crate::models::billing_wallet::{
    BillingWallet, COLLECTION_NAME as BILLING_WALLETS, PurchasedCreditExpiryItem,
    PurchasedCreditExpiryOperation,
};
use crate::models::credits::Credits;
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use mongodb::options::ReturnDocument;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;
pub const PURCHASED_CREDIT_LIFETIME_DAYS: i64 = 365;
const EXPIRY_WALLET_BATCH: i64 = 100;
const EXPIRY_PURCHASE_BATCH: usize = 100;
const EXPIRY_OPERATION_LEASE_SECS: i64 = 600;
// Lago v1.50 VoidService applies synchronously in the request. Waiting a full
// day before retrying empty history is conservative protection against a double void.
const EXPIRY_REDISPATCH_QUIET_SECS: i64 = 24 * 60 * 60;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExpiringPurchase {
    pub(super) transaction_id: String,
    pub(super) settled_at: DateTime<Utc>,
    pub(super) remaining: Credits,
}

/// Expire the unused FIFO remainder of paid wallet transactions after one
/// year. Lago's wallet-level `expiration_at` expires the whole wallet at one
/// instant and cannot model rolling purchases. Lago v1.50 traceable wallets
/// expose per-inbound `remaining_credit_amount`; older non-traceable wallets
/// fall back to the local wallet balance and the same FIFO ordering.
pub async fn expire_purchased_credits(
    db: &mongodb::Database,
    lago: &dyn LagoApi,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    super::exact_migration::require_ready(db).await?;
    let wallets: Vec<bson::Document> = db
        .collection::<bson::Document>(BILLING_WALLETS)
        .find(doc! { "lago_wallet_id": { "$ne": null } })
        .sort(doc! {"topup_expiry_checked_at":1,"updated_at":1})
        .limit(recovery_batch::limit(EXPIRY_WALLET_BATCH))
        .await?
        .try_collect()
        .await?;
    let mut expired_transactions = 0;
    let mut failures = Failures::default();
    for raw in wallets {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        let result: AppResult<()> = recovery_batch::work(async {
            // Rotate the bounded batch even when Lago is unavailable or this
            // wallet has no purchases, preventing the oldest 100 wallets from
            // starving every other billing owner.
            db.collection::<BillingWallet>(BILLING_WALLETS)
                .update_one(
                    doc! { "_id": raw.get("_id") },
                    doc! { "$set": { "topup_expiry_checked_at": bson::DateTime::from_chrono(now), } },
                )
                .await?;
            let wallet: BillingWallet = recovery_batch::decode(&raw)?;
            if !super::reconcile::continue_reconcile() {
                return Ok(());
            }
            if let Some(operation) = wallet.active_topup_expiry.clone() {
                match acquire_expiry_operation(db, &wallet, operation, now).await? {
                    Some(operation) => {
                        match complete_expiry_operation(db, lago, &wallet, operation.clone(), now).await {
                            Ok(completed) => expired_transactions += completed,
                            Err(error) => {
                                tracing::warn!(
                                    owner_id = %wallet.owner_id,
                                    %error,
                                    "failed to recover purchased-credit expiry operation"
                                );
                                mark_expiry_blocked(db, &operation, Utc::now()).await?;
                                return Err(error);
                            }
                        }
                    }
                    None => {
                        tracing::debug!(
                            owner_id = %wallet.owner_id,
                            "purchased-credit expiry operation is leased by another reconciler"
                        );
                    }
                }
                return Ok(());
            }
            let Some(wallet_id) = wallet.lago_wallet_id.as_deref() else {
                return Ok(());
            };
            if !super::sandbox_usage::delivery::can_start_void(db, &wallet, &raw).await? {
                return Ok(());
            }
            let transactions = match lago.wallet_transactions(wallet_id).await {
                Ok(transactions) => transactions,
                Err(error) => {
                    tracing::warn!(owner_id = %wallet.owner_id,
     %error,
     "failed to list Lago wallet transactions for expiry");
                    return Err(error);
                }
            };
            if !transactions.iter().any(is_settled_purchase) {
                return Ok(());
            }
            if wallet.active_wallet_transfer.is_some() { return Ok(()); }
            let raw_history = raw.contains_key(super::sandbox_financial_revision::REVISION_FIELD);
            // Local refunds count towards pending but cannot fund a provider
            // void until the provider has counted them.
            let local = if raw_history {
                let mut session = db.client().start_session().await?;
                super::sandbox_usage::delivery::resting_totals(db, &mut session, &wallet).await?
            } else {
                Default::default()
            };
            let mut protected = wallet
                .pending_lago_debits
                .checked_sub(local.pending)?
                .checked_add(local.charges)?
                .checked_add(wallet.reserved_credits)?
                .checked_add(wallet.pending_transfer_out_credits)?
                .max(Credits::ZERO);
            let wallet_balance = if has_traceable_purchase_balances(&transactions) {
                Credits::ZERO
            } else {
                match super::webhook::provider_snapshot(lago, &wallet).await {
                    Ok(reading) if raw_history && reading.binding_mismatch => return Ok(()),
                    Ok(reading) => reading.balance,
                    Err(error) => {
                        tracing::warn!(owner_id = %wallet.owner_id,
     %error,
     "failed to read exact Lago wallet balance for expiry");
                        return Err(error);
                    }
                }
            };
        let transferred: Vec<BillingTransferredPurchaseLot> = db
            .collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS)
            .find(doc! {"owner_id": &wallet.owner_id})
            .await?
            .try_collect()
            .await?;
        let eligible = if lago.supports_wallet_transfers()
            && has_traceable_purchase_balances(&transactions)
        {
            match lago.wallet_transfer_eligible(wallet_id).await {
                Ok(eligible) => eligible,
                Err(error) => {
                    tracing::warn!(owner_id=%wallet.owner_id,%error,"Provider targeted expiry eligibility unavailable");
                    false
                }
            }
        } else {
            false
        };
        if !transferred.is_empty() && !eligible {
            let remaining_ids: Vec<_> = transactions
                .iter()
                .filter(|row| {
                    is_settled_purchase(row)
                        && row
                            .remaining_credit
                            .is_none_or(|remaining| remaining > Credits::ZERO)
                })
                .map(|row| &row.id)
                .collect();
            db.collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS).update_many(
                doc! {"owner_id":&wallet.owner_id,"dest_lago_txn_id":{"$in":remaining_ids},"expires_at":{"$lte":bson::DateTime::from_chrono(now)}},
                doc! {"$set":{"expiry_blocked_reason":"targeted_provider_unavailable","expiry_blocked_at":bson::DateTime::from_chrono(now)}}).await?;
            tracing::error!(owner_id=%wallet.owner_id,"Transferred purchase expiry requires atomic provider capability");
            return Ok(());
        }
        if eligible && !transferred.is_empty() {
            db.collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS)
                .update_many(
                    doc! {"owner_id":&wallet.owner_id,"expiry_blocked_reason":{"$ne":null}},
                    doc! {"$unset":{"expiry_blocked_reason":"","expiry_blocked_at":""}},
                )
                .await?;
        }
        let targeted = eligible;
        if targeted {
            let effective = match super::webhook::provider_snapshot(lago, &wallet).await {
                Ok(reading) if raw_history && reading.binding_mismatch => return Ok(()),
                Ok(reading) => reading.balance,
                Err(error) => {
                    tracing::warn!(owner_id=%wallet.owner_id,%error,"Provider expiry effective balance unavailable");
                    return Ok(());
                }
            };
            let remaining = Credits::checked_sum(
                transactions
                    .iter()
                    .filter(|row| is_settled_purchase(row))
                    .map(|row| {
                        row.remaining_credit
                            .unwrap_or(Credits::ZERO)
                            .max(Credits::ZERO)
                    }),
            )?;
            protected = protected.checked_add(
                remaining
                    .checked_sub(effective.max(Credits::ZERO))?
                    .max(Credits::ZERO),
            )?;
        }
        let mut transactions = transactions;
        for transaction in &mut transactions {
            if let Some(lot) = transferred
                .iter()
                .find(|lot| lot.dest_lago_txn_id.eq_ignore_ascii_case(&transaction.id))
            {
                transaction.settled_at = Some(lot.original_settled_at);
            }
        }
            let purchases = purchased_remaining(transactions, wallet_balance, protected)?;
            // Populate the paid/expiry timestamps well before credits become due,
            // so history surfaces remain truthful without waiting for the expiry
            // mutation itself.
            if !super::reconcile::continue_reconcile() {
                return Ok(());
            }
            let sessions = backfill_session_expiry(db, &wallet.owner_id, &purchases, now).await?;
            if !super::reconcile::continue_reconcile() {
                return Ok(());
            }
            let expired = prepare_expired_purchases(db, &wallet.owner_id, purchases, now, if targeted { 10_000_000_000 } else { 10_000_000 }).await?;
            let amount = expired
                .iter()
                .map(|purchase| purchase.remaining)
                .try_fold(Credits::ZERO, Credits::checked_add)?;
            if amount <= Credits::ZERO {
                return Ok(());
            }
            let operation_id = Uuid::new_v4().to_string();
            let processing_token = Uuid::new_v4().to_string();
            let operation = PurchasedCreditExpiryOperation {
                provider_targeted: targeted,
                operation_id,
                processing_token,
                lease_until: now + Duration::seconds(EXPIRY_OPERATION_LEASE_SECS),
                amount,
                items: expired
                    .iter()
                    .map(|purchase| PurchasedCreditExpiryItem {
                    transferred_lot_id: transferred
                        .iter()
                        .find(|lot| {
                            lot.dest_lago_txn_id
                                .eq_ignore_ascii_case(&purchase.transaction_id)
                        })
                        .map(|lot| lot.id.clone()),
                        lago_purchase_transaction_id: purchase.transaction_id.clone(),
                        reference_id: sessions.get(&purchase.transaction_id).map_or_else(
                            || purchase.transaction_id.clone(),
                            |session| session.id.clone(),
                        ),
                        amount: purchase.remaining,
                        settled_at: purchase.settled_at,
                    })
                    .collect(),
                dispatch_attempts: 0,
                processing_lease_until: None,
                processing_lease_token: None,
                dispatch_started_at: None,
                unresolved_reported_at: None,
                lago_void_transaction_id: None,
                wallet_balance_applied: false,
                history_applied: false,
                created_at: now,
                updated_at: now,
            };
            let operation_bson = bson::to_bson(&operation).map_err(|error| {
                crate::errors::AppError::Internal(format!(
                    "failed to encode purchased-credit expiry operation: {error}"
                ))
            })?;
            let pending_credits = amount;
            let claim = db
                .collection::<BillingWallet>(BILLING_WALLETS)
                .find_one_and_update(
                    doc! {
                        "_id": &wallet.id,
                        "$or": [
                            { "active_topup_expiry": { "$exists": false } },
                            { "active_topup_expiry": null },
                        ],
                        "pending_topup_expiry_credits": { "$in": [0_i64, null] },
                        "stripe_enrollment.reversal_holds.0": { "$exists": false },
                        "active_wallet_transfer": null,
                        "pending_transfer_out_credits": { "$in": [0_i64, null] },
                        // Recompute if a concurrent request changed protected funds.
                        "$expr": { "$and": [
                            { "$eq": [{ "$ifNull": ["$reserved_credits", 0_i64] }, wallet.reserved_credits] },
                            { "$eq": [{ "$ifNull": ["$pending_lago_debits", 0_i64] }, wallet.pending_lago_debits] },
                            // A completed expiry advances this generation before
                            // clearing its operation; reject older purchase reads.
                            { "$eq": [{ "$ifNull": ["$snapshot_generation", 0_i64] }, wallet.snapshot_generation] },
                        ] },
                    },
                    vec![
                        doc! { "$set": {
                            "active_topup_expiry": { "$literal": operation_bson },
                            "pending_topup_expiry_credits": pending_credits,
                            "updated_at": "$$NOW",
                        }},
                        doc! { "$set": {
                            "active_topup_expiry.lease_until": expiry_deadline(),
                            "active_topup_expiry.processing_lease_until": expiry_deadline(),
                            "active_topup_expiry.processing_lease_token": "$active_topup_expiry.processing_token",
                        }},
                    ],
                )
                .return_document(ReturnDocument::After)
                .await?;
            let Some(operation) = claim.and_then(|wallet| wallet.active_topup_expiry) else {
                return Ok(());
            };
            match complete_expiry_operation(db, lago, &wallet, operation.clone(), now).await {
                Ok(completed) => expired_transactions += completed,
                Err(error) => {
                    tracing::warn!(
                        owner_id = %wallet.owner_id,
                        %amount,
                        %error,
                        "failed to complete purchased-credit expiry operation"
                    );
                    mark_expiry_blocked(db, &operation, Utc::now()).await?;
                    return Err(error);
                }
            }
            Ok(())
        })
        .await;
        // The existing checked-at update rotates every selected wallet; no
        // second metadata write is needed after a malformed or failed wallet.
        if let Err(error) = result {
            failures.note(error);
        }
    }
    failures.finish(expired_transactions)
}

async fn mark_expiry_blocked(
    db: &mongodb::Database,
    operation: &PurchasedCreditExpiryOperation,
    now: DateTime<Utc>,
) -> AppResult<()> {
    if operation.provider_targeted {
        let ids: Vec<_> = operation
            .items
            .iter()
            .filter_map(|item| item.transferred_lot_id.as_deref())
            .collect();
        if !ids.is_empty() {
            db.collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS).update_many(
                doc! {"_id":{"$in":ids}},doc! {"$set":{"expiry_blocked_reason":"targeted_expiry_recovery_pending","expiry_blocked_at":bson::DateTime::from_chrono(now)}}).await?;
        }
    }
    Ok(())
}

async fn prepare_expired_purchases(
    db: &mongodb::Database,
    owner_id: &str,
    purchases: Vec<ExpiringPurchase>,
    now: DateTime<Utc>,
    step: i128,
) -> AppResult<Vec<ExpiringPurchase>> {
    let _ = (db, owner_id);
    // No local carry: provider remainder is authoritative.
    let cutoff = now
        - Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS)
        - if step == 10_000_000_000 {
            Duration::seconds(1)
        } else {
            Duration::zero()
        };
    let mut expired = Vec::new();
    for mut purchase in purchases.into_iter().filter(|p| p.settled_at <= cutoff) {
        let residue = Credits::from_pico(purchase.remaining.pico() % step)?;
        purchase.remaining = purchase.remaining.checked_sub(residue)?;
        if purchase.remaining > Credits::ZERO && expired.len() < EXPIRY_PURCHASE_BATCH {
            expired.push(purchase);
        }
    }
    Ok(expired)
}

fn expiry_deadline() -> bson::Document {
    doc! { "$dateAdd": { "startDate": "$$NOW", "unit": "second", "amount": EXPIRY_OPERATION_LEASE_SECS } }
}

async fn acquire_expiry_operation(
    db: &mongodb::Database,
    wallet: &BillingWallet,
    operation: PurchasedCreditExpiryOperation,
    _now: DateTime<Utc>,
) -> AppResult<Option<PurchasedCreditExpiryOperation>> {
    let processing_token = Uuid::new_v4().to_string();
    let updated = db
        .collection::<BillingWallet>(BILLING_WALLETS)
        .find_one_and_update(
            doc! {
                "_id": &wallet.id,
                "active_topup_expiry.operation_id": &operation.operation_id,
                "$expr": { "$lte": [processing_deadline(), "$$NOW"] },
            },
            vec![doc! { "$set": {
                "active_topup_expiry.processing_token": &processing_token,
                "active_topup_expiry.lease_until": legacy_deadline(),
                "active_topup_expiry.processing_lease_until": expiry_deadline(),
                "active_topup_expiry.processing_lease_token": &processing_token,
                "active_topup_expiry.updated_at": "$$NOW",
                "updated_at": "$$NOW",
            }}],
        )
        .return_document(ReturnDocument::After)
        .await?;
    Ok(updated.and_then(|wallet| wallet.active_topup_expiry))
}

async fn renew_expiry_operation(
    db: &mongodb::Database,
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
) -> AppResult<bool> {
    let result = db
        .collection::<BillingWallet>(BILLING_WALLETS)
        .update_one(
            live_operation_filter(wallet, operation),
            vec![doc! { "$set": {
                "active_topup_expiry.lease_until": legacy_deadline(),
                "active_topup_expiry.processing_lease_until": expiry_deadline(),
                "active_topup_expiry.processing_lease_token": &operation.processing_token,
                "active_topup_expiry.updated_at": "$$NOW",
            }}],
        )
        .await?;
    Ok(result.matched_count == 1)
}

pub(super) async fn complete_expiry_operation(
    db: &mongodb::Database,
    lago: &dyn LagoApi,
    wallet: &BillingWallet,
    operation: PurchasedCreditExpiryOperation,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    complete_with_renewal(
        db,
        lago,
        wallet,
        operation,
        now,
        std::time::Duration::from_secs(60),
    )
    .await
}

async fn complete_with_renewal(
    db: &mongodb::Database,
    lago: &dyn LagoApi,
    wallet: &BillingWallet,
    operation: PurchasedCreditExpiryOperation,
    now: DateTime<Utc>,
    cadence: std::time::Duration,
) -> AppResult<u64> {
    let cleanup_started = AtomicBool::new(false);
    let work =
        complete_expiry_operation_inner(db, lago, wallet, operation.clone(), now, &cleanup_started);
    run_with_expiry_renewal(db, wallet, &operation, work, cadence, &cleanup_started).await
}

async fn run_with_expiry_renewal(
    db: &mongodb::Database,
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
    work: impl std::future::Future<Output = AppResult<u64>>,
    cadence: std::time::Duration,
    cleanup_started: &AtomicBool,
) -> AppResult<u64> {
    // Renewal touches the wallet too: keep polling the work while a renewal
    // waits for its transaction, and drop cancelled work before releasing.
    let result = {
        tokio::pin!(work);
        tokio::select! {
            biased;
            result = &mut work => result,
            result = async {
                let mut renewal = tokio::time::interval(cadence);
                renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                renewal.tick().await;
                loop {
                    renewal.tick().await;
                    #[cfg(test)]
                    dispatch_tests::renewal_count_before_renewal().await;
                    if !renew_expiry_operation(db, wallet, operation).await? {
                        #[cfg(test)]
                        dispatch_tests::renewal_count_lost();
                        return Ok(0);
                    }
                }
            } => {
                // Removal can commit before its acknowledgement is polled.
                // Once only exact-token cleanup remains, await its result even
                // if renewal sees that removal first; all money is durable.
                if cleanup_started.load(Ordering::Relaxed) {
                    work.await
                } else {
                    result
                }
            }
        }
    };
    // Release upgraded processing immediately. Preserve the legacy deadline
    // when a POST may be uncertain: old binaries ignore dispatch markers.
    // A stored receipt or definite refusal can safely release both deadlines.
    db.collection::<BillingWallet>(BILLING_WALLETS)
        .update_one(
            operation_filter(wallet, operation),
            vec![doc! { "$set": {
                "active_topup_expiry.processing_lease_until": bson::DateTime::from_millis(0),
                "active_topup_expiry.processing_lease_token": &operation.processing_token,
                "active_topup_expiry.lease_until": { "$cond": [
                    { "$ne": [{ "$ifNull": ["$active_topup_expiry.lago_void_transaction_id", bson::Bson::Null] }, bson::Bson::Null] },
                    bson::DateTime::from_millis(0),
                    { "$max": ["$active_topup_expiry.lease_until", retry_deadline()] },
                ] },
            }}],
        )
        .await?;
    result
}

async fn complete_expiry_operation_inner(
    db: &mongodb::Database,
    lago: &dyn LagoApi,
    wallet: &BillingWallet,
    mut operation: PurchasedCreditExpiryOperation,
    now: DateTime<Utc>,
    cleanup_started: &AtomicBool,
) -> AppResult<u64> {
    let Some(wallet_id) = wallet.lago_wallet_id.as_deref() else {
        return Ok(0);
    };
    let void_transaction_id = match operation.lago_void_transaction_id.clone() {
        Some(transaction_id) => transaction_id,
        None => {
            let transaction_id = if operation.provider_targeted {
                let input = super::lago_client::WalletExpiryInput {
                    operation_id: operation.operation_id.clone(),
                    wallet_id: wallet_id.into(),
                    lots: operation
                        .items
                        .iter()
                        .map(|item| super::lago_client::WalletTransferLotInput {
                            source_transaction_id: item.lago_purchase_transaction_id.clone(),
                            amount_credits: item.amount,
                        })
                        .collect(),
                };
                let receipt = match lago.wallet_expiration_receipt(&input.operation_id).await {
                    Ok(Some(receipt)) => Ok(receipt),
                    Ok(None) => lago.expire_wallet_lots(&input).await,
                    Err(error) => Err(error),
                };
                let receipt = match receipt {
                    Ok(receipt) => receipt,
                    Err(AppError::ValidationError(_)) => {
                        // The versioned provider persisted a terminal rejected
                        // receipt, so the operation identity cannot later debit.
                        db.collection::<BillingWallet>(BILLING_WALLETS).update_one(operation_filter(wallet,&operation),
                            doc! {"$unset":{"active_topup_expiry":""},"$set":{"pending_topup_expiry_credits":Credits::ZERO}})
                            .await?;
                        return Ok(0);
                    }
                    Err(error @ AppError::BillingProviderUnavailable(_)) => {
                        // The atomic provider may have committed before losing
                        // its response. Retain the hold and replay this same
                        // operation identity during the next recovery pass.
                        return Err(recovery_batch::waiting(error));
                    }
                    Err(error) => return Err(error),
                };
                if !receipt
                    .operation_id
                    .eq_ignore_ascii_case(&input.operation_id)
                    || !receipt.wallet_id.eq_ignore_ascii_case(&input.wallet_id)
                    || receipt.status != "committed"
                    || receipt.amount_credits != operation.amount
                    || receipt.transaction_id.is_empty()
                    || receipt.lots.len() != input.lots.len()
                    || !receipt
                        .lots
                        .iter()
                        .zip(&input.lots)
                        .all(|(received, expected)| {
                            received
                                .source_transaction_id
                                .eq_ignore_ascii_case(&expected.source_transaction_id)
                                && received.amount_credits == expected.amount_credits
                        })
                {
                    return Err(AppError::Conflict(
                        "Provider expiry receipt does not match its immutable request".into(),
                    ));
                }
                receipt.transaction_id
            } else {
                // Names are receipt labels, not provider idempotency keys.
                let operation_name =
                    purchased_credit_expiry_transaction_name(&operation.operation_id);
                let transactions = match lago.wallet_transactions(wallet_id).await {
                    Ok(transactions) => transactions,
                    Err(error) => {
                        report_unresolved(db, wallet, &operation).await?;
                        return Err(error);
                    }
                };
                let recovered = transactions
                    .iter()
                    .find(|transaction| {
                        transaction.name.as_deref() == Some(operation_name.as_str())
                    })
                    .map(|transaction| transaction.id.clone());
                match recovered {
                    Some(transaction_id) => transaction_id,
                    None => {
                        let Some(window) = start_dispatch(db, wallet, &operation).await? else {
                            report_unresolved(db, wallet, &operation).await?;
                            return Ok(0);
                        };
                        match lago
                            .dispatch_wallet_void(
                                wallet_id,
                                operation.amount,
                                &operation.operation_id,
                                &window,
                            )
                            .await
                        {
                            ProviderDispatch::Applied(receipt) => receipt,
                            ProviderDispatch::Refused(error) => {
                                db.collection::<BillingWallet>(BILLING_WALLETS).update_one(
                                operation_filter(wallet, &operation),
                                doc! { "$set": {
                                    "active_topup_expiry.dispatch_started_at": bson::Bson::Null,
                                    "active_topup_expiry.unresolved_reported_at": bson::Bson::Null,
                                    "active_topup_expiry.lease_until": bson::DateTime::from_millis(0),
                                }},
                            ).await?;
                                return Err(error);
                            }
                            ProviderDispatch::AlreadyExists(error)
                            | ProviderDispatch::Ambiguous(error) => {
                                report_unresolved(db, wallet, &operation).await?;
                                return Err(recovery_batch::waiting(error));
                            }
                        }
                    }
                }
            };
            let update = db
                .collection::<BillingWallet>(BILLING_WALLETS)
                .update_one(
                    operation_filter(wallet, &operation),
                    doc! {
                        "$set": {
                            "active_topup_expiry.lago_void_transaction_id": &transaction_id,
                            "active_topup_expiry.updated_at": bson::DateTime::from_chrono(now),
                            "updated_at": bson::DateTime::from_chrono(now),
                        },
                    },
                )
                .await?;
            if update.matched_count == 0 {
                return Ok(0);
            }
            operation.lago_void_transaction_id = Some(transaction_id.clone());
            transaction_id
        }
    };
    if !operation.wallet_balance_applied {
        // credits_balance is the reliable OSS Lago field, but it does not
        // include the current period's un-invoiced usage. Subtract the same
        // current_usage amount as refresh_wallet_balances before publishing
        // the post-void local balance, or expiry could re-expose spent credit.
        let snapshot = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! { "_id": &wallet.id })
            .await?
            .ok_or_else(|| crate::errors::AppError::Internal("expiry wallet disappeared".into()))?;
        let balance = super::webhook::provider_snapshot(lago, &snapshot).await?;
        if super::webhook::apply_balance(db, &snapshot, balance, Some(&operation))
            .await?
            .is_none()
        {
            return Ok(0);
        }
        operation.wallet_balance_applied = true;
    }
    finalize_session_expiry(db, &wallet.owner_id, &operation, &void_transaction_id).await?;
    let mut all_ledgered = true;
    for item in &operation.items {
        let dedupe_key = format!(
            "topup-expired:{}:{}",
            item.reference_id, void_transaction_id
        );
        let ledgered = super::ledger::ledger_dedupe_exists(db, &dedupe_key).await?;
        all_ledgered &= ledgered;
    }
    if !all_ledgered {
        tracing::warn!(
            owner_id = %wallet.owner_id,
            operation_id = %operation.operation_id,
            "purchased-credit expiry remains pending until every ledger entry is durable"
        );
        return Ok(0);
    }
    cleanup_started.store(true, Ordering::Relaxed);
    let completed = db
        .collection::<BillingWallet>(BILLING_WALLETS)
        .update_one(
            operation_filter(wallet, &operation),
            doc! {
                "$unset": { "active_topup_expiry": "" },
                "$set": {
                    "pending_topup_expiry_credits": Credits::ZERO,
                    "updated_at": bson::DateTime::from_chrono(now),
                },
            },
        )
        .await?;
    #[cfg(test)]
    dispatch_tests::renewal_count_completed().await;
    Ok(if completed.modified_count == 1 {
        operation.items.len() as u64
    } else {
        0
    })
}

fn processing_deadline() -> bson::Document {
    // An old takeover changes processing_token but ignores the additive fields.
    // Its original lease must remain authoritative until it expires.
    doc! { "$cond": [
        { "$eq": ["$active_topup_expiry.processing_lease_token", "$active_topup_expiry.processing_token"] },
        { "$ifNull": ["$active_topup_expiry.processing_lease_until", "$active_topup_expiry.lease_until"] },
        "$active_topup_expiry.lease_until",
    ] }
}

fn retry_deadline() -> bson::Document {
    doc! { "$cond": [
        { "$ne": [{ "$ifNull": ["$active_topup_expiry.dispatch_started_at", bson::Bson::Null] }, bson::Bson::Null] },
        { "$dateAdd": { "startDate": "$active_topup_expiry.dispatch_started_at",
            "unit": "second", "amount": EXPIRY_REDISPATCH_QUIET_SECS } },
        bson::DateTime::from_millis(0),
    ] }
}

fn legacy_deadline() -> bson::Document {
    doc! { "$max": [expiry_deadline(), retry_deadline(), "$active_topup_expiry.lease_until"] }
}

async fn start_dispatch(
    db: &mongodb::Database,
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
) -> AppResult<Option<DispatchWindow>> {
    let mut filter = live_operation_filter(wallet, operation);
    filter.insert(
        "active_topup_expiry.lago_void_transaction_id",
        bson::Bson::Null,
    );
    filter.insert(
        "active_topup_expiry.dispatch_started_at",
        operation
            .dispatch_started_at
            .map(bson::DateTime::from_chrono),
    );
    let retry = operation.dispatch_started_at.is_some();
    if retry {
        filter.insert(
            "$expr",
            doc! { "$and": [
                { "$gt": [processing_deadline(), "$$NOW"] },
                { "$lte": [retry_deadline(), "$$NOW"] },
            ] },
        );
    }
    let update = vec![doc! { "$set": {
        "active_topup_expiry.dispatch_started_at": "$$NOW",
        "active_topup_expiry.dispatch_attempts": { "$add": [
            { "$max": [ { "$ifNull": ["$active_topup_expiry.dispatch_attempts", 0_i64] }, if retry { 1_i64 } else { 0_i64 } ] }, 1_i64
        ] },
        "active_topup_expiry.processing_lease_until": processing_deadline(),
        "active_topup_expiry.processing_lease_token": &operation.processing_token,
        // Keep old binaries from dispatching during the uncertainty period.
        "active_topup_expiry.lease_until": { "$dateAdd": {
            "startDate": "$$NOW", "unit": "second", "amount": EXPIRY_REDISPATCH_QUIET_SECS,
        } },
    }}];
    let concern = mongodb::options::WriteConcern::builder()
        .w(mongodb::options::Acknowledgment::Majority)
        .journal(true)
        .build();
    if !retry {
        let saved = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .update_one(filter, update)
            .write_concern(concern)
            .await?;
        return Ok((saved.matched_count == 1).then(DispatchWindow::capture));
    }
    // The timestamp CAS and metadata audit commit together: neither a crash
    // nor a transaction retry can record two events for one admitted attempt.
    let mut session = db.client().start_session().await?;
    let database = db.clone();
    let captured_wallet = wallet.clone();
    let captured_operation = operation.clone();
    let attempt = session
        .start_transaction()
        .write_concern(concern)
        .and_run2(async move |session| {
            let result = redispatch_in_session(
                &database,
                session,
                &captured_wallet,
                &captured_operation,
                &filter,
                &update,
            )
            .await;
            crate::services::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)?;
    let window = attempt.map(|_| DispatchWindow::capture());
    if let Some(attempt) = attempt {
        tracing::warn!(wallet_id = %wallet.id, operation_id = %operation.operation_id, attempt,
            "Retrying unresolved purchased-credit expiry after 24 hours without a receipt");
    }
    Ok(window)
}

async fn redispatch_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
    filter: &bson::Document,
    update: &[bson::Document],
) -> AppResult<Option<i64>> {
    let saved = db
        .collection::<BillingWallet>(BILLING_WALLETS)
        .find_one_and_update(filter.clone(), update.to_vec())
        .return_document(ReturnDocument::After)
        .session(&mut *session)
        .await?;
    let Some(active) = saved.and_then(|wallet| wallet.active_topup_expiry) else {
        return Ok(None);
    };
    let key = crate::services::audit_service::audit_chain_hmac_key().ok_or_else(|| {
        crate::errors::AppError::Internal("Audit key unavailable for expiry retry".into())
    })?;
    crate::services::audit_service::log_system_event_in_session(
        db,
        session,
        key,
        "billing_expiry_redispatched",
        serde_json::json!({
            "wallet_id": wallet.id,
            "operation_id": operation.operation_id,
            "attempt": active.dispatch_attempts,
        }),
    )
    .await?;
    Ok(Some(active.dispatch_attempts))
}

async fn report_unresolved(
    db: &mongodb::Database,
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
) -> AppResult<()> {
    if operation.unresolved_reported_at.is_some() {
        return Ok(());
    }
    let mut filter = operation_filter(wallet, operation);
    filter.insert(
        "active_topup_expiry.dispatch_started_at",
        doc! { "$ne": bson::Bson::Null },
    );
    filter.insert(
        "active_topup_expiry.lago_void_transaction_id",
        bson::Bson::Null,
    );
    filter.insert(
        "active_topup_expiry.unresolved_reported_at",
        bson::Bson::Null,
    );
    let reported = db
        .collection::<BillingWallet>(BILLING_WALLETS)
        .update_one(
            filter,
            vec![doc! { "$set": {
                "active_topup_expiry.unresolved_reported_at": "$$NOW",
            }}],
        )
        .await?;
    if reported.modified_count == 1 {
        tracing::error!(owner_id = %wallet.owner_id, operation_id = %operation.operation_id,
            "Purchased-credit expiry dispatch is unresolved; retrying history, then the void after 24 hours without a receipt");
    }
    Ok(())
}

pub(super) async fn unresolved_diagnostics(
    db: &mongodb::Database,
) -> AppResult<Vec<super::BillingStartupDiagnostic>> {
    let filter = doc! {
        "active_topup_expiry.dispatch_started_at": { "$ne": bson::Bson::Null },
        "active_topup_expiry.lago_void_transaction_id": bson::Bson::Null,
        "$or": [
            { "active_topup_expiry.unresolved_reported_at": { "$ne": bson::Bson::Null } },
            { "$expr": { "$lte": [processing_deadline(), "$$NOW"] } },
        ],
    };
    let collection = db.collection::<BillingWallet>(BILLING_WALLETS);
    let count = collection.count_documents(filter.clone()).await?;
    if count == 0 {
        return Ok(vec![]);
    }
    let wallets: Vec<BillingWallet> = collection
        .find(filter)
        .sort(doc! { "active_topup_expiry.dispatch_started_at": 1 })
        .limit(5)
        .await?
        .try_collect()
        .await?;
    let detected_at = wallets
        .first()
        .and_then(|w| w.active_topup_expiry.as_ref())
        .and_then(|op| op.unresolved_reported_at.or(op.dispatch_started_at))
        .unwrap_or_else(Utc::now);
    let samples = wallets
        .into_iter()
        .filter_map(|wallet| {
            let operation = wallet.active_topup_expiry?;
            Some(format!(
                "wallet {} / operation {} / retry after {}",
                wallet.id,
                operation.operation_id,
                operation
                    .dispatch_started_at
                    .map(|at| (at + Duration::seconds(EXPIRY_REDISPATCH_QUIET_SECS)).to_rfc3339())
                    .unwrap_or_default()
            ))
        })
        .collect::<Vec<_>>()
        .join("; ");
    Ok(vec![super::BillingStartupDiagnostic {
        severity: super::DiagnosticSeverity::Info,
        technical_details: None,
        code: "billing_expiry_unresolved".into(),
        summary: "Purchased-credit expiry needs a provider receipt".into(),
        detail: format!("{count} unresolved operations; first samples: {samples}"),
        remediation: "No operator action is required. Each pass reads Lago history; if it stays empty, one retry becomes eligible 24 hours after the last dispatch (sample deadlines above), then waits for the next reconcile pass.".into(),
        detected_at,
    }])
}

fn live_operation_filter(
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
) -> bson::Document {
    let mut filter = operation_filter(wallet, operation);
    filter.insert("$expr", doc! { "$gt": [processing_deadline(), "$$NOW"] });
    filter
}

fn operation_filter(
    wallet: &BillingWallet,
    operation: &PurchasedCreditExpiryOperation,
) -> mongodb::bson::Document {
    doc! {
        "_id": &wallet.id,
        "active_topup_expiry.operation_id": &operation.operation_id,
        "active_topup_expiry.processing_token": &operation.processing_token,
    }
}

fn has_traceable_purchase_balances(transactions: &[LagoWalletTransaction]) -> bool {
    let purchased: Vec<&LagoWalletTransaction> = transactions
        .iter()
        .filter(|transaction| is_settled_purchase(transaction))
        .collect();
    !purchased.is_empty()
        && purchased
            .iter()
            .all(|transaction| transaction.remaining_credit.is_some())
}

fn is_settled_purchase(transaction: &LagoWalletTransaction) -> bool {
    transaction.status == "settled"
        && transaction.transaction_status == "purchased"
        && transaction.transaction_type == "inbound"
        && transaction.credit_amount > Credits::ZERO
}

pub(super) fn purchased_remaining(
    transactions: Vec<LagoWalletTransaction>,
    wallet_balance: Credits,
    protected_credits: Credits,
) -> AppResult<Vec<ExpiringPurchase>> {
    let mut reversed = HashMap::<String, Credits>::new();
    for transaction in &transactions {
        if transaction.status == "settled"
            && transaction.transaction_type == "outbound"
            && transaction.transaction_status == "voided"
            && let Some(id) = &transaction.reversed_purchase_transaction_id
        {
            let amount = reversed.entry(id.clone()).or_default();
            *amount = amount.checked_add(transaction.credit_amount)?;
        }
    }
    let mut purchased: Vec<LagoWalletTransaction> = transactions
        .into_iter()
        .filter(is_settled_purchase)
        .collect();
    purchased.sort_by(|left, right| {
        left.settled_at
            .unwrap_or(left.created_at)
            .cmp(&right.settled_at.unwrap_or(right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    });
    let traceable = purchased
        .iter()
        .all(|transaction| transaction.remaining_credit.is_some());
    let mut remaining = if traceable {
        purchased
            .iter()
            .map(|transaction| {
                transaction
                    .remaining_credit
                    .unwrap_or(Credits::ZERO)
                    .max(Credits::ZERO)
            })
            .collect::<Vec<_>>()
    } else {
        let nominal = purchased
            .iter()
            .map(|transaction| {
                let adjustment = reversed.remove(&transaction.id).unwrap_or_default();
                if adjustment < Credits::ZERO || adjustment > transaction.credit_amount {
                    return Err(crate::errors::AppError::BillingProviderUnavailable(
                        "Invalid Lago purchase reversal history".into(),
                    ));
                }
                Ok(transaction.credit_amount.checked_sub(adjustment)?)
            })
            .collect::<AppResult<Vec<_>>>()?;
        if !reversed.is_empty() {
            return Err(crate::errors::AppError::BillingProviderUnavailable(
                "Lago reversal history references an unknown purchase".into(),
            ));
        }
        let total = Credits::checked_sum(nominal.iter().copied())?;
        let mut consumed = total
            .checked_sub(wallet_balance.max(Credits::ZERO))?
            .max(Credits::ZERO);
        nominal
            .into_iter()
            .map(|amount| {
                let spent = consumed.min(amount);
                consumed = consumed.checked_sub(spent)?;
                amount.checked_sub(spent)
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    // Usage already settled or requests already admitted before the sweep are
    // entitled to the credits they reserved. Lago may not have consumed those
    // events yet, so remove the protected amount from FIFO remainders before
    // deciding what can expire.
    let mut protected = protected_credits.max(Credits::ZERO);
    for amount in &mut remaining {
        let held = protected.min(*amount);
        *amount = amount.checked_sub(held)?;
        protected = protected.checked_sub(held)?;
        if protected == Credits::ZERO {
            break;
        }
    }
    Ok(purchased
        .into_iter()
        .zip(remaining)
        .map(|(transaction, remaining)| ExpiringPurchase {
            transaction_id: transaction.id,
            settled_at: transaction.settled_at.unwrap_or(transaction.created_at),
            remaining,
        })
        .collect())
}

async fn backfill_session_expiry(
    db: &mongodb::Database,
    owner_id: &str,
    purchases: &[ExpiringPurchase],
    now: DateTime<Utc>,
) -> AppResult<HashMap<String, BillingTopUpSession>> {
    let ids: Vec<&str> = purchases
        .iter()
        .map(|purchase| purchase.transaction_id.as_str())
        .collect();
    let mut sessions = HashMap::new();
    if ids.is_empty() {
        return Ok(sessions);
    }
    let collection = db.collection::<BillingTopUpSession>(BILLING_TOPUP_SESSIONS);
    let rows: Vec<BillingTopUpSession> = collection
        .find(doc! { "owner_id": owner_id, "lago_wallet_transaction_id": { "$in": &ids } , })
        .await?
        .try_collect()
        .await?;
    for session in rows {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        let Some(purchase) = purchases.iter().find(|purchase| {
            session.lago_wallet_transaction_id.as_deref() == Some(purchase.transaction_id.as_str())
        }) else {
            continue;
        };
        let expires_at = purchase.settled_at + Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS);
        let set = doc! {
            "paid_at": bson::DateTime::from_chrono(purchase.settled_at),
            "credits_expire_at": bson::DateTime::from_chrono(expires_at),
            "updated_at": bson::DateTime::from_chrono(now),
        };
        collection
            .update_one(doc! { "_id": &session.id }, doc! { "$set": set })
            .await?;
        sessions.insert(purchase.transaction_id.clone(), session);
    }
    Ok(sessions)
}

async fn finalize_session_expiry(
    db: &mongodb::Database,
    owner_id: &str,
    operation: &PurchasedCreditExpiryOperation,
    void_transaction_id: &str,
) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    let database = db.clone();
    let owner = owner_id.to_string();
    let operation = operation.clone();
    let void_id = void_transaction_id.to_string();
    session
        .start_transaction()
        .write_concern(
            mongodb::options::WriteConcern::builder()
                .w(mongodb::options::Acknowledgment::Majority)
                .journal(true)
                .build(),
        )
        .and_run2(async move |session| {
            let result =
                finalize_history_in_session(&database, &owner, &operation, &void_id, session).await;
            crate::services::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)?;
    Ok(())
}

async fn finalize_history_in_session(
    database: &mongodb::Database,
    owner: &str,
    operation: &PurchasedCreditExpiryOperation,
    void_id: &str,
    session: &mut mongodb::ClientSession,
) -> AppResult<()> {
    let wallets = database.collection::<BillingWallet>(BILLING_WALLETS);
    let claimed = wallets
        .update_one(
            doc! {
                "owner_id": &owner,
                "active_topup_expiry.operation_id": &operation.operation_id,
                "active_topup_expiry.processing_token": &operation.processing_token,
                "active_topup_expiry.history_applied": { "$ne": true },
            },
            doc! { "$set": { "active_topup_expiry.history_applied": true } },
        )
        .session(&mut *session)
        .await?;
    if claimed.modified_count == 0 {
        return Ok(());
    }
    let collection = database.collection::<BillingTopUpSession>(BILLING_TOPUP_SESSIONS);
    for item in &operation.items {
        if let Some(id) = &item.transferred_lot_id {
            database.collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS).update_one(
                doc! {"_id":id,"owner_id":owner,"expiry_void_transaction_id":{"$ne":void_id}},
                doc! {"$inc":{"expired_credits":item.amount},"$unset":{"expiry_blocked_reason":"","expiry_blocked_at":""},"$set":{"expiry_void_transaction_id":void_id,
                    "credits_expired_at":bson::DateTime::from_chrono(operation.created_at)}})
                .session(&mut *session).await?;
            continue;
        }
        let mut cursor = collection
            .find(doc! {
                "owner_id": &owner,
                "lago_wallet_transaction_id": &item.lago_purchase_transaction_id,
            })
            .session(&mut *session)
            .await?;
        let rows: Vec<BillingTopUpSession> =
            crate::db::read_documents(&mut cursor, session).await?;
        for row in rows {
            // Old operations lack history_applied. Their receipt
            // already identifies a history write completed before
            // the cutover or a crash; do not add that amount twice.
            if row.expiry_void_transaction_id.as_deref() == Some(void_id) {
                continue;
            }
            let total = row.expired_credits.checked_add(item.amount)?;
            collection
                .update_one(
                    doc! { "_id": &row.id },
                    doc! {
                        "$set": {
                            "paid_at": bson::DateTime::from_chrono(item.settled_at),
                            "credits_expire_at": bson::DateTime::from_chrono(
                                item.settled_at + Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS),
                            ),
                            "expired_credits": total,
                            "credits_expired_at": bson::DateTime::from_chrono(
                                operation.created_at,
                            ),
                            "expiry_void_transaction_id": &void_id,
                            "updated_at": bson::DateTime::from_chrono(Utc::now()),
                        },
                    },
                )
                .session(&mut *session)
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::billing_ledger::{
        BillingLedgerEntry, BillingLedgerEventType, COLLECTION_NAME as BILLING_LEDGER,
    };
    use crate::models::billing_topup_session::BillingTopUpStatus;
    use crate::models::billing_wallet::{CollectionState, PlanKind};
    use crate::services::billing::lago_client::{
        Entitlement, LagoAck, LagoError, LagoEvent, LagoUsage, LagoWallet, OwnerProvisionInput,
    };
    use crate::test_utils::connect_test_database;
    use chrono::TimeZone;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    fn transaction(
        id: &str,
        credits: i64,
        remaining: Option<i64>,
        settled_at: DateTime<Utc>,
    ) -> LagoWalletTransaction {
        LagoWalletTransaction {
            id: id.to_string(),
            status: "settled".to_string(),
            transaction_status: "purchased".to_string(),
            transaction_type: "inbound".to_string(),
            credit_amount: crate::models::credits::Credits::from_micros(credits),
            remaining_credit: remaining.map(crate::models::credits::Credits::from_micros),
            name: None,
            reversed_purchase_transaction_id: None,
            settled_at: Some(settled_at),
            created_at: settled_at,
        }
    }
    #[test]
    fn traceable_fifo_remainders_protect_in_flight_usage() {
        let first = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let second = Utc.with_ymd_and_hms(2025, 6, 1, 0, 0, 0).unwrap();
        let result = purchased_remaining(
            vec![
                transaction("new", 5_000_000, Some(5_000_000), second),
                transaction("old", 10_000_000, Some(4_000_000), first),
            ],
            Credits::from_whole(9),
            Credits::from_whole(2),
        )
        .unwrap();
        assert_eq!(result[0].transaction_id, "old");
        assert_eq!(result[0].remaining, Credits::from_micros(2_000_000));
        assert_eq!(result[1].remaining, Credits::from_micros(5_000_000));
    }
    #[test]
    fn stripe_lot_reversal_and_traceable_transfer_remainder_are_not_double_counted() {
        let first = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let second = first + Duration::days(30);
        // 100 external credits, 20 refunded and 30 transferred leave 50.
        // On a traceable provider its remainder already includes both debits.
        let mut reversal = transaction("refund", 20_000_000, None, second);
        reversal.transaction_type = "outbound".into();
        reversal.transaction_status = "voided".into();
        reversal.reversed_purchase_transaction_id = Some("stripe-lot".into());
        let mut purchase = transaction("stripe-lot", 100_000_000, Some(50_000_000), first);
        purchase.name = Some("NyxID external credit purchase".into());
        let remaining = purchased_remaining(
            vec![purchase, reversal.clone()],
            Credits::ZERO,
            Credits::from_whole(10),
        )
        .unwrap();
        assert_eq!(remaining[0].remaining, Credits::from_whole(40));
        assert_eq!(remaining[0].settled_at, first);
        // Nontraceable FIFO subtracts the explicit refund from its source lot
        // before attributing ordinary use, protecting the newer purchased lot.
        let remaining = purchased_remaining(
            vec![
                transaction("stripe-lot", 100_000_000, None, first),
                transaction("new-lot", 100_000_000, None, second),
                reversal,
            ],
            Credits::from_whole(130),
            Credits::from_whole(10),
        )
        .unwrap();
        assert_eq!(remaining[0].remaining, Credits::from_whole(20));
        assert_eq!(remaining[1].remaining, Credits::from_whole(100));
    }

    #[test]
    fn legacy_wallet_balance_is_allocated_fifo() {
        let first = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let second = Utc.with_ymd_and_hms(2025, 6, 1, 0, 0, 0).unwrap();
        let result = purchased_remaining(
            vec![
                transaction("old", 10_000_000, None, first),
                transaction("new", 5_000_000, None, second),
            ],
            Credits::from_whole(7),
            Credits::ZERO,
        )
        .unwrap();
        assert_eq!(result[0].remaining, Credits::from_micros(2_000_000));
        assert_eq!(result[1].remaining, Credits::from_micros(5_000_000));
    }
    #[test]
    fn traceability_requires_every_settled_purchase_to_report_a_remainder() {
        let settled_at = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        assert!(has_traceable_purchase_balances(&[transaction(
            "traceable",
            1_000_000,
            Some(500_000),
            settled_at,
        )]));
        assert!(!has_traceable_purchase_balances(&[transaction(
            "legacy", 1_000_000, None, settled_at,
        )]));
    }
    #[tokio::test]
    async fn tiny_expiry_residues_do_not_starve_actionable_purchases_and_clear_when_consumed() {
        let db = connect_test_database("expiry_carry_batch").await.unwrap();
        let now = Utc::now();
        let settled_at = now - Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS + 1);
        let mut purchases = (0..EXPIRY_PURCHASE_BATCH)
            .map(|i| ExpiringPurchase {
                transaction_id: format!("tiny-{i}"),
                settled_at,
                remaining: Credits::from_pico(1).unwrap(),
            })
            .collect::<Vec<_>>();
        purchases.push(ExpiringPurchase {
            transaction_id: "actionable".into(),
            settled_at,
            remaining: "1.000000123456".parse().unwrap(),
        });
        let expired = prepare_expired_purchases(&db, "owner", purchases.clone(), now, 10_000_000)
            .await
            .unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].transaction_id, "actionable");
        assert_eq!(expired[0].remaining, Credits::from_whole(1));
        // The removed write-only carry never funded expiry. Assert the actual
        // provider residue instead: it stays available for later spending.
        assert_eq!(
            purchases
                .last()
                .unwrap()
                .remaining
                .checked_sub(expired[0].remaining)
                .unwrap(),
            "0.000000123456".parse().unwrap()
        );
        for purchase in &mut purchases {
            purchase.remaining = Credits::ZERO;
        }
        assert!(
            prepare_expired_purchases(&db, "owner", purchases, now, 10_000_000)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.collection::<bson::Document>("billing_expiry_carry")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    #[tokio::test]
    async fn partial_expiry_history_accumulates_once_and_fences_stale_workers() {
        let db = connect_test_database("expiry_history_exact").await.unwrap();
        let now = Utc::now();
        let mut operation = PurchasedCreditExpiryOperation {
            provider_targeted: false,
            operation_id: "first".into(),
            processing_token: "worker-first".into(),
            lease_until: now + Duration::minutes(1),
            amount: "0.125".parse().unwrap(),
            items: vec![PurchasedCreditExpiryItem {
                transferred_lot_id: None,
                lago_purchase_transaction_id: "purchase".into(),
                reference_id: "topup".into(),
                amount: "0.125".parse().unwrap(),
                settled_at: now - Duration::days(366),
            }],
            dispatch_attempts: 0,
            processing_lease_until: None,
            processing_lease_token: None,
            dispatch_started_at: None,
            unresolved_reported_at: None,
            lago_void_transaction_id: Some("void-first".into()),
            wallet_balance_applied: true,
            history_applied: false,
            created_at: now,
            updated_at: now,
        };
        let wallets = db.collection::<bson::Document>(BILLING_WALLETS);
        wallets
            .insert_one(doc! {
                "_id": "wallet",
                "owner_id": "owner",
                "active_topup_expiry": bson::to_bson(&operation).unwrap(),
            })
            .await
            .unwrap();
        db.collection::<bson::Document>(BILLING_TOPUP_SESSIONS)
            .insert_one(doc! {
                "_id": "topup",
                "owner_id": "owner",
                "idempotency_key": "topup",
                "amount_credits": 5_i64,
                "lago_wallet_id": "lago-wallet",
                "lago_wallet_transaction_id": "purchase",
                "status": "checkout_created",
                "expired_credits_micros": 2_000_000_i64,
                "expiry_void_transaction_id": "previous-void",
                "created_at": bson::DateTime::from_chrono(now),
                "updated_at": bson::DateTime::from_chrono(now),
            })
            .await
            .unwrap();
        for _ in 0..2 {
            finalize_session_expiry(&db, "owner", &operation, "void-first")
                .await
                .unwrap();
        }
        let sessions = db.collection::<BillingTopUpSession>(BILLING_TOPUP_SESSIONS);
        assert_eq!(
            sessions
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap()
                .expired_credits
                .to_string(),
            "2.125"
        );
        let stale = operation.clone();
        operation.operation_id = "second".into();
        operation.processing_token = "worker-second".into();
        operation.lago_void_transaction_id = Some("void-second".into());
        operation.amount = "0.00001".parse().unwrap();
        operation.items[0].amount = operation.amount;
        wallets
            .update_one(
                doc! {},
                doc! { "$set": { "active_topup_expiry": bson::to_bson(&operation).unwrap() } },
            )
            .await
            .unwrap();
        for _ in 0..2 {
            finalize_session_expiry(&db, "owner", &operation, "void-second")
                .await
                .unwrap();
        }
        finalize_session_expiry(&db, "owner", &stale, "void-first")
            .await
            .unwrap();
        // A legacy crash may have written history without the new marker.
        wallets
            .update_one(
                doc! {},
                doc! { "$unset": { "active_topup_expiry.history_applied": "" } },
            )
            .await
            .unwrap();
        finalize_session_expiry(&db, "owner", &operation, "void-second")
            .await
            .unwrap();
        assert_eq!(
            sessions
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap()
                .expired_credits
                .to_string(),
            "2.12501"
        );
    }
    struct TargetedFixture {
        settled: i64,
        expected_void: i64,
        transactions: Vec<LagoWalletTransaction>,
        enabled: AtomicBool,
        receipts: std::sync::Mutex<Option<super::super::lago_client::WalletExpiryReceipt>>,
        calls: AtomicUsize,
    }
    struct ExpiryLago {
        targeted: Option<TargetedFixture>,
        transaction: LagoWalletTransaction,
        current_usage_cents: i64,
        void_calls: AtomicUsize,
        reserve_before_return: Option<(mongodb::Database, String)>,
        reservation_applied: AtomicBool,
    }
    #[async_trait::async_trait]
    impl LagoApi for ExpiryLago {
        fn supports_wallet_transfers(&self) -> bool {
            self.targeted
                .as_ref()
                .is_some_and(|value| value.enabled.load(Ordering::SeqCst))
        }
        async fn wallet_transfer_eligible(&self, _: &str) -> AppResult<bool> {
            Ok(self.supports_wallet_transfers())
        }
        async fn wallet_expiration_receipt(
            &self,
            _: &str,
        ) -> AppResult<Option<super::super::lago_client::WalletExpiryReceipt>> {
            Ok(self
                .targeted
                .as_ref()
                .and_then(|fixture| fixture.receipts.lock().unwrap().clone()))
        }
        async fn expire_wallet_lots(
            &self,
            input: &super::super::lago_client::WalletExpiryInput,
        ) -> AppResult<super::super::lago_client::WalletExpiryReceipt> {
            let fixture = self.targeted.as_ref().expect("targeted fixture");
            fixture.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(input.lots.len(), 1);
            assert_eq!(input.lots[0].source_transaction_id, "received");
            assert_eq!(
                input.lots[0].amount_credits,
                Credits::from_whole(fixture.expected_void)
            );
            let result = super::super::lago_client::WalletExpiryReceipt {
                operation_id: input.operation_id.clone(),
                wallet_id: input.wallet_id.clone(),
                status: "committed".into(),
                transaction_id: "targeted-expiry-transaction".into(),
                amount_credits: input.lots[0].amount_credits,
                lots: input.lots.clone(),
            };
            *fixture.receipts.lock().unwrap() = Some(result);
            Err(AppError::BillingProviderUnavailable(
                "simulated committed targeted expiry response loss".into(),
            ))
        }
        async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
            Ok(owner.external_customer_id.clone())
        }
        async fn ensure_subscription(
            &self,
            customer_id: &str,
            plan_code: &str,
        ) -> AppResult<String> {
            Ok(format!("{customer_id}:{plan_code}"))
        }
        async fn ensure_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
            Ok(LagoWallet {
                id: format!("{customer_id}:wallet"),
                balance_credits: crate::models::credits::Credits::from_whole(10),
            })
        }
        async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
            Ok(LagoAck {
                transaction_id: event.transaction_id.clone(),
            })
        }
        async fn record_events_batch(
            &self,
            events: &[LagoEvent],
        ) -> Result<Vec<LagoAck>, LagoError> {
            Ok(events
                .iter()
                .map(|event| LagoAck {
                    transaction_id: event.transaction_id.clone(),
                })
                .collect())
        }
        async fn current_usage(
            &self,
            customer_id: &str,
            subscription_id: &str,
        ) -> AppResult<LagoUsage> {
            crate::services::billing::lago_client::require_subscription_id(subscription_id)?;
            Ok(LagoUsage {
                customer_id: customer_id.to_string(),
                subscription_id: subscription_id.to_string(),
                raw: serde_json::json!({
                                    "customer_usage": {
                                        "total_amount_cents": self.current_usage_cents,
                                    }
                                }
                ),
            })
        }
        async fn wallet_balance(&self, _customer_id: &str) -> AppResult<i64> {
            Ok(7)
        }
        async fn wallet_balance_credits(&self, _customer_id: &str) -> AppResult<Credits> {
            let Some(fixture) = &self.targeted else {
                return Ok(Credits::from_whole(7));
            };
            let voided = fixture
                .receipts
                .lock()
                .unwrap()
                .as_ref()
                .map_or(Credits::ZERO, |receipt| receipt.amount_credits);
            Ok(Credits::from_whole(fixture.settled).checked_sub(voided)?)
        }
        async fn entitlements(&self, _subscription_id: &str) -> AppResult<Vec<Entitlement>> {
            Ok(Vec::new())
        }
        async fn wallet_transactions(
            &self,
            _wallet_id: &str,
        ) -> AppResult<Vec<LagoWalletTransaction>> {
            if let Some((db, wallet_id)) = &self.reserve_before_return
                && !self.reservation_applied.swap(true, Ordering::SeqCst)
            {
                db.collection::<BillingWallet>(BILLING_WALLETS)
                    .update_one(
                        doc! { "_id": wallet_id },
                        doc! { "$inc": { "reserved_credits": 1_i64 } },
                    )
                    .await?;
            }
            if let Some(targeted) = &self.targeted {
                let mut rows = targeted.transactions.clone();
                if let Some(receipt) = targeted.receipts.lock().unwrap().as_ref() {
                    let lot = rows.iter_mut().find(|row| row.id == "received").unwrap();
                    lot.remaining_credit = Some(
                        lot.remaining_credit
                            .unwrap()
                            .checked_sub(receipt.amount_credits)?,
                    );
                }
                return Ok(rows);
            }
            Ok(vec![self.transaction.clone()])
        }
        async fn void_wallet_credits(
            &self,
            wallet_id: &str,
            amount: Credits,
            _operation_id: &str,
        ) -> AppResult<String> {
            assert_eq!(wallet_id, "lago-wallet-1");
            assert_eq!(amount, Credits::from_whole(3));
            self.void_calls.fetch_add(1, Ordering::SeqCst);
            Ok("void-transaction-1".to_string())
        }
    }
    fn raw_row(id: &str, amount: i64, now: DateTime<Utc>) -> bson::Document {
        use crate::{
            models::usage_meter::{UsageFunding, UsageStatus},
            services::billing::{meter, sandbox_runtime::METRICS, sandbox_usage::delivery},
        };
        let mut row = meter::new_meter_row(now);
        row.id = id.into();
        row.transaction_id = row.id.clone();
        row.billing_request_id = row.id.clone();
        row.billing_owner_id = "owner".into();
        row.actor_user_id = "owner".into();
        row.wallet_id = Some("wallet".into());
        row.status = UsageStatus::Finalized;
        row.released = true;
        row.operation = Some(delivery::RAW_ORIGIN.into());
        row.metric = METRICS[0];
        row.quantity = Some(amount);
        row.funding = Some(UsageFunding {
            settled: true,
            wallet_charge_credits: Some(Credits::from_whole(amount)),
            ..Default::default()
        });
        bson::to_document(&row).unwrap()
    }

    #[tokio::test]
    async fn targeted_expiry_protects_local_charges_without_a_local_refund() {
        use crate::{
            models::usage_meter::COLLECTION_NAME as METER,
            services::security_readiness_service::ready_test_replica,
            test_utils::connect_transaction_test_database,
        };
        let db = connect_transaction_test_database("expiry_local").await;
        ready_test_replica(&db).await;
        let now = Utc::now();
        let due = transaction(
            "received",
            10_000_000,
            Some(10_000_000),
            now - Duration::days(366),
        );
        let lago = ExpiryLago {
            targeted: Some(TargetedFixture {
                settled: 10,
                expected_void: 7,
                transactions: vec![due.clone()],
                enabled: AtomicBool::new(true),
                receipts: std::sync::Mutex::new(None),
                calls: AtomicUsize::new(0),
            }),
            transaction: due,
            current_usage_cents: 0,
            void_calls: AtomicUsize::new(0),
            reserve_before_return: None,
            reservation_applied: AtomicBool::new(false),
        };
        let at = bson::DateTime::from_chrono(now);
        db.collection::<bson::Document>(BILLING_WALLETS)
            .insert_one(doc! {
                "_id":"wallet","owner_id":"owner","lago_customer_id":"owner","lago_wallet_id":"provider",
                "lago_subscription_id":"subscription","plan_kind":"prepaid","collection_state":"good",
                "sandbox_financial_revision":2_i64, "balance_credits":Credits::from_whole(10),
                "reserved_credits":Credits::ZERO, "pending_lago_debits":Credits::from_whole(1),
                "created_at":at,"updated_at":at,"balance_synced_at":at,
            })
            .await
            .unwrap();
        // Pending is 1. The provider has neither row, so the charge of 3
        // stays funded even if the refund of 2 never reaches it.
        db.collection::<bson::Document>(METER)
            .insert_many([raw_row("charge", 3, now), raw_row("refund", -2, now)])
            .await
            .unwrap();

        // The fixture commits the void and loses its first response.
        assert_eq!(expire_purchased_credits(&db, &lago, now).await.unwrap(), 0);
        let target = lago.targeted.as_ref().unwrap();
        assert_eq!(
            target.receipts.lock().unwrap().as_ref().unwrap().lots[0].amount_credits,
            Credits::from_whole(7)
        );
        assert_eq!(
            expire_purchased_credits(&db, &lago, now + Duration::minutes(11))
                .await
                .unwrap(),
            1
        );
        assert_eq!(target.calls.load(Ordering::SeqCst), 1);
        let finished = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! {"_id":"wallet"})
            .await
            .unwrap()
            .unwrap();
        assert!(finished.active_topup_expiry.is_none());
        assert_eq!(finished.balance_credits, Credits::from_whole(3));
        assert_eq!(finished.pending_lago_debits, Credits::from_whole(1));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn targeted_expiry_protects_local_charge_or_reservation_after_raw_refund() {
        use crate::{
            models::usage_meter::COLLECTION_NAME as METER,
            services::{
                billing::{reconcile::mark_lago_acked, webhook},
                security_readiness_service::ready_test_replica,
            },
            test_utils::connect_transaction_test_database,
        };
        for reserved in [0, 2] {
            let db = connect_transaction_test_database("expiry_refund").await;
            ready_test_replica(&db).await;
            let now = Utc::now();
            let due = transaction(
                "received",
                10_000_000,
                Some(10_000_000),
                now - Duration::days(366),
            );
            let lago = ExpiryLago {
                targeted: Some(TargetedFixture {
                    settled: 10,
                    expected_void: 6,
                    transactions: vec![due.clone()],
                    enabled: AtomicBool::new(true),
                    receipts: std::sync::Mutex::new(None),
                    calls: AtomicUsize::new(0),
                }),
                transaction: due,
                current_usage_cents: 200,
                void_calls: AtomicUsize::new(0),
                reserve_before_return: None,
                reservation_applied: AtomicBool::new(false),
            };
            // Last full read was 10 - 4. A local charge or reservation of 2
            // offsets a refund of 2 that has already reduced provider usage.
            let at = bson::DateTime::from_chrono(now);
            let wallets = db.collection::<BillingWallet>(BILLING_WALLETS);
            let read = || wallets.find_one(doc! {"_id":"wallet"});
            db.collection::<bson::Document>(BILLING_WALLETS).insert_one(doc! {
                "_id":"wallet","owner_id":"owner","lago_customer_id":"owner","lago_wallet_id":"provider",
                "lago_subscription_id":"subscription","plan_kind":"prepaid","collection_state":"good",
                "sandbox_financial_revision":2_i64, "balance_credits":Credits::from_whole(6),
                "reserved_credits":Credits::from_whole(reserved), "pending_lago_debits":Credits::from_whole(-reserved),
                "created_at":at,"updated_at":at,"balance_synced_at":at,
            }).await.unwrap();
            assert_eq!(
                read().await.unwrap().unwrap().available_credits().unwrap(),
                Credits::from_whole(6)
            );
            let rows = db.collection::<bson::Document>(METER);
            for amount in [-2, 2 - reserved] {
                if amount == 0 {
                    continue;
                }
                let id = if amount < 0 { "refund" } else { "charge" };
                rows.insert_one(raw_row(id, amount, now)).await.unwrap();
            }
            let refund = doc! {"_id":"refund"};
            let target = lago.targeted.as_ref().unwrap();
            let requests = db.collection::<bson::Document>("billing_wallet_refresh_requests");
            for state in [doc! {"raw_attempt":"sending"}, doc! {"raw_uncertain":true}] {
                rows.update_one(refund.clone(), doc! {"$set":state})
                    .await
                    .unwrap();
                assert_eq!(expire_purchased_credits(&db, &lago, now).await.unwrap(), 0);
                assert_eq!(target.calls.load(Ordering::SeqCst), 0);
                assert_eq!(
                    requests
                        .delete_one(doc! {"_id":"wallet"})
                        .await
                        .unwrap()
                        .deleted_count,
                    1
                );
                rows.update_one(
                    refund.clone(),
                    doc! {"$unset":{"raw_attempt":"","raw_uncertain":""}},
                )
                .await
                .unwrap();
            }
            webhook::queue_refresh(&db, "wallet", None).await.unwrap();
            let old = requests
                .find_one(doc! {"_id":"wallet"})
                .await
                .unwrap()
                .unwrap();
            mark_lago_acked(&db, "refund").await.unwrap();
            assert_eq!(expire_purchased_credits(&db, &lago, now).await.unwrap(), 0);
            let prior = doc! {"_id":"wallet", "token":old.get_str("token").unwrap()};
            assert_eq!(requests.delete_one(prior).await.unwrap().deleted_count, 0);
            assert_eq!(target.calls.load(Ordering::SeqCst), 0);
            assert!(read().await.unwrap().unwrap().active_topup_expiry.is_none());
            webhook::service_refresh_requests(&db, &lago).await.unwrap();
            let refreshed = read().await.unwrap().unwrap();
            assert_eq!(refreshed.balance_credits, Credits::from_whole(8));
            assert_eq!(
                refreshed.pending_lago_debits,
                Credits::from_whole(2 - reserved)
            );
            assert_eq!(
                refreshed.available_credits().unwrap(),
                Credits::from_whole(6)
            );

            // The fixture commits the void and loses its first response.
            assert_eq!(expire_purchased_credits(&db, &lago, now).await.unwrap(), 0);
            assert_eq!(target.calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                target.receipts.lock().unwrap().as_ref().unwrap().lots[0].amount_credits,
                Credits::from_whole(6)
            );
            assert_eq!(
                expire_purchased_credits(&db, &lago, now + Duration::minutes(11))
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(target.calls.load(Ordering::SeqCst), 1);
            let finished = read().await.unwrap().unwrap();
            assert!(finished.active_topup_expiry.is_none());
            assert_eq!(finished.available_credits().unwrap(), Credits::ZERO);
            db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn targeted_expiry_recovers_receipt_preserves_mixed_lots_and_reports_unavailable() {
        use crate::test_utils::connect_transaction_test_database;
        let db = connect_transaction_test_database("targeted_expiry_mixed").await;
        let now = Utc::now();
        let old = now - Duration::days(366);
        let mut granted = transaction("granted", 2_000_000, Some(2_000_000), now);
        granted.transaction_status = "granted".into();
        let lago = ExpiryLago {
            targeted: Some(TargetedFixture {
                settled: 7,
                expected_void: 2,
                transactions: vec![
                    transaction("received", 4_000_000, Some(3_000_000), now),
                    transaction("direct", 2_000_000, Some(2_000_000), now),
                    granted,
                ],
                enabled: AtomicBool::new(false),
                receipts: std::sync::Mutex::new(None),
                calls: AtomicUsize::new(0),
            }),
            transaction: transaction("unused", 1_000_000, Some(1_000_000), now),
            current_usage_cents: 100,
            void_calls: AtomicUsize::new(0),
            reserve_before_return: None,
            reservation_applied: AtomicBool::new(false),
        };
        db.collection::<bson::Document>(BILLING_WALLETS).insert_one(doc! {
            "_id":"wallet-targeted","owner_id":"owner-targeted","lago_customer_id":"owner-targeted",
            "sandbox_financial_revision":1_i64,
            "lago_wallet_id":"lago-wallet-targeted","lago_subscription_id":"subscription","plan_kind":"prepaid",
            "balance_credits":Credits::from_whole(6),"reserved_credits":Credits::from_whole(1),
            "pending_lago_debits":Credits::ZERO,"overdraft_cap_credits":Credits::ZERO,"has_payment_instrument":false,
            "collection_state":"good","exact_accounting_version":2,"created_at":bson::DateTime::from_chrono(now),"updated_at":bson::DateTime::from_chrono(now),
            "balance_synced_at":bson::DateTime::from_chrono(now)
        }).await.unwrap();
        let ledger_key = &super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY;
        super::super::ledger::append_chained_entry(
            &db,
            super::super::ledger::exact_entry(
                "owner-targeted",
                "targeted-opening",
                "opening_balance",
                "targeted-opening".into(),
                super::super::ledger::transfer(
                    "wallet:owner-targeted".into(),
                    "external:lago".into(),
                    Credits::from_whole(6),
                ),
                None,
            ),
            ledger_key,
        )
        .await
        .unwrap();
        let lots = db.collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS);
        lots.insert_one(BillingTransferredPurchaseLot {
            id: "received-lot".into(),
            transfer_id: "transfer".into(),
            owner_id: "owner-targeted".into(),
            source_owner_id: "donor".into(),
            source_lago_purchase_txn_id: "source".into(),
            dest_lago_txn_id: "received".into(),
            lago_wallet_id: "lago-wallet-targeted".into(),
            original_settled_at: old,
            expires_at: old + Duration::days(365),
            amount: Credits::from_whole(4),
            expired_credits: Credits::ZERO,
            expiry_void_transaction_id: None,
            credits_expired_at: None,
            expiry_blocked_reason: None,
            expiry_blocked_at: None,
            created_at: now,
        })
        .await
        .unwrap();
        assert_eq!(expire_purchased_credits(&db, &lago, now).await.unwrap(), 0);
        assert!(
            super::super::startup_diagnostics(&db)
                .await
                .unwrap()
                .iter()
                .any(|item| item.code == "billing_transferred_purchase_expiry")
        );
        let targeted = lago.targeted.as_ref().unwrap();
        targeted.enabled.store(true, Ordering::SeqCst);
        assert_eq!(
            expire_purchased_credits(&db, &lago, now + Duration::seconds(1))
                .await
                .unwrap(),
            0
        );
        let wallet = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! {"_id":"wallet-targeted"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wallet.pending_topup_expiry_credits, Credits::from_whole(2));
        assert!(
            wallet
                .active_topup_expiry
                .as_ref()
                .is_some_and(|op| op.provider_targeted)
        );
        // A raw acknowledgement after dispatch must not strand receipt recovery.
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        db.collection::<bson::Document>(BILLING_WALLETS)
            .update_one(
                doc! {"_id":"wallet-targeted"},
                doc! {"$set":{"raw_ack_pending_refresh":true},"$inc":{"snapshot_generation":1_i64}},
            )
            .await
            .unwrap();
        assert_eq!(
            expire_purchased_credits(&db, &lago, now + Duration::minutes(11))
                .await
                .unwrap(),
            1
        );
        assert_eq!(targeted.calls.load(Ordering::SeqCst), 1);
        assert_eq!(lago.void_calls.load(Ordering::SeqCst), 0);
        let lot = lots
            .find_one(doc! {"_id":"received-lot"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lot.expired_credits, Credits::from_whole(2));
        assert!(lot.expiry_blocked_at.is_none());
        let wallet = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! {"_id":"wallet-targeted"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wallet.pending_topup_expiry_credits, Credits::ZERO);
        assert!(wallet.active_topup_expiry.is_none());
        // The expiry read must leave the delivery mark for a normal full refresh.
        assert_eq!(
            db.collection::<bson::Document>(BILLING_WALLETS)
                .count_documents(doc! {"_id":"wallet-targeted","raw_ack_pending_refresh":true})
                .await
                .unwrap(),
            1
        );
        assert_eq!(wallet.balance_credits, Credits::from_whole(4));
        assert_eq!(wallet.reserved_credits, Credits::from_whole(1));
        let provider_rows = lago
            .wallet_transactions("lago-wallet-targeted")
            .await
            .unwrap();
        for (id, expected) in [("received", 1), ("direct", 2), ("granted", 2)] {
            let row = provider_rows.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.remaining_credit, Some(Credits::from_whole(expected)));
        }
        let posting = db
            .collection::<BillingLedgerEntry>(BILLING_LEDGER)
            .find_one(doc! {"movement":"topup_expired"})
            .await
            .unwrap()
            .unwrap();
        assert!(
            posting
                .postings
                .iter()
                .all(|posting| posting.amount == Credits::from_whole(2))
        );
        let report = super::super::ledger::verify_chain(&db, ledger_key, None, None, None)
            .await
            .unwrap();
        assert_eq!(report.status, super::super::ledger::BillingLedgerStatus::Ok);
        super::super::account_reconciliation::run_once(&db)
            .await
            .unwrap();
        let integrity = db
            .collection::<crate::models::chain_verify_status::ChainVerifyStatus>(
                crate::models::chain_verify_status::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":super::super::account_reconciliation::CHECK_ID})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            integrity.outcome,
            crate::models::chain_verify_status::ChainVerifyOutcome::Ok
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn targeted_cent_residues_do_not_starve_newer_due_lots() {
        let db = connect_test_database("targeted_residues").await.unwrap();
        let now = Utc::now();
        let old = now - Duration::days(366);
        let mut purchases = (0..EXPIRY_PURCHASE_BATCH)
            .map(|i| ExpiringPurchase {
                transaction_id: format!("residue-{i}"),
                settled_at: old,
                remaining: "0.0099".parse().unwrap(),
            })
            .collect::<Vec<_>>();
        purchases.push(ExpiringPurchase {
            transaction_id: "actionable".into(),
            settled_at: old,
            remaining: "1.019".parse().unwrap(),
        });
        purchases.push(ExpiringPurchase {
            transaction_id: "truncated-timestamp".into(),
            settled_at: now - Duration::days(365),
            remaining: Credits::from_whole(1),
        });
        let expired = prepare_expired_purchases(&db, "owner", purchases, now, 10_000_000_000)
            .await
            .unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].transaction_id, "actionable");
        assert_eq!(expired[0].remaining, "1.01".parse().unwrap());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn expiry_sweep_voids_updates_history_and_ledgers() {
        let Some(db) = connect_test_database("topup_expiry_full_sweep").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let now = Utc.with_ymd_and_hms(2026, 8, 21, 0, 0, 0).unwrap();
        let paid_at = now - Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS + 1);
        db.collection::<BillingWallet>(BILLING_WALLETS)
            .insert_one(BillingWallet {
                snapshot_generation: 0,
                tax_generation: 0,
                stripe_enrollment: None,
                tax_guard_token: None,
                id: "wallet-1".to_string(),
                owner_id: "owner-1".to_string(),
                lago_customer_id: "customer-1".to_string(),
                lago_wallet_id: Some("lago-wallet-1".to_string()),
                lago_subscription_id: Some("subscription-1".to_string()),
                plan_kind: PlanKind::Prepaid,
                balance_credits: crate::models::credits::Credits::from_whole(10),
                reserved_credits: crate::models::credits::Credits::from_whole(0),
                pending_lago_debits: crate::models::credits::Credits::from_whole(0),
                pending_topup_expiry_credits: crate::models::credits::Credits::from_whole(0),
                pending_transfer_out_credits: crate::models::credits::Credits::ZERO,
                active_wallet_transfer: None,
                has_payment_instrument: false,
                overdraft_cap_credits: crate::models::credits::Credits::from_whole(0),
                suspended: false,
                collection_state: CollectionState::Good,
                topup_expiry_checked_at: None,
                active_topup_expiry: None,
                balance_synced_at: now,
                created_at: paid_at,
                updated_at: now,
            })
            .await
            .expect("insert wallet");
        db.collection::<BillingTopUpSession>(BILLING_TOPUP_SESSIONS)
            .insert_one(BillingTopUpSession {
                id: "topup-1".to_string(),
                owner_id: "owner-1".to_string(),
                idempotency_key: "topup-key-1".to_string(),
                amount_credits: 5,
                stripe_purchase: None,
                lago_wallet_id: "lago-wallet-1".to_string(),
                lago_wallet_transaction_id: Some("purchase-1".to_string()),
                lago_invoice_id: Some("invoice-1".to_string()),
                payment_url: None,
                payment_provider: Some("stripe".to_string()),
                status: BillingTopUpStatus::CheckoutCreated,
                paid_at: None,
                credits_expire_at: None,
                expired_credits: crate::models::credits::Credits::from_micros(0),
                transferred_out_credits: Credits::ZERO,
                credits_expired_at: None,
                expiry_void_transaction_id: None,
                created_at: paid_at,
                updated_at: paid_at,
            })
            .await
            .expect("insert top-up session");
        let lago = ExpiryLago {
            targeted: None,
            transaction: transaction("purchase-1", 5_000_000, Some(3_000_000), paid_at),
            current_usage_cents: 100,
            void_calls: AtomicUsize::new(0),
            reserve_before_return: None,
            reservation_applied: AtomicBool::new(false),
        };
        use crate::services::billing::sandbox_standing::pair_fixture;
        pair_fixture::seed(&db, &["owner-1"]).await;
        let expired = expire_purchased_credits(&db, &lago, now)
            .await
            .expect("expire purchased credits");
        let wallet = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! { "_id": "wallet-1" })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let session = db
            .collection::<BillingTopUpSession>(BILLING_TOPUP_SESSIONS)
            .find_one(doc! { "_id": "topup-1" })
            .await
            .expect("find top-up")
            .expect("top-up exists");
        let ledger = db
            .collection::<BillingLedgerEntry>(BILLING_LEDGER)
            .find_one(doc! { "movement": "topup_expired" })
            .await
            .expect("find ledger")
            .expect("expiry ledger entry exists");
        pair_fixture::assert_removed(&db, &["owner-1"]).await;
        assert_eq!(expired, 1);
        assert_eq!(lago.void_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            wallet.balance_credits,
            crate::models::credits::Credits::from_whole(6)
        );
        assert_eq!(session.paid_at, Some(paid_at));
        assert_eq!(
            session.credits_expire_at,
            Some(paid_at + Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS))
        );
        assert_eq!(
            session.expired_credits,
            crate::models::credits::Credits::from_micros(3_000_000)
        );
        assert_eq!(session.credits_expired_at, Some(now));
        assert_eq!(
            session.expiry_void_transaction_id.as_deref(),
            Some("void-transaction-1")
        );
        assert_eq!(ledger.event_type, BillingLedgerEventType::AccountingV2);
        assert_eq!(ledger.movement.as_deref(), Some("topup_expired"));
        assert_eq!(ledger.postings[0].amount, Credits::from_whole(3));
        assert_eq!(ledger.transaction_id.as_deref(), Some("void-transaction-1"));
    }
    #[tokio::test]
    async fn expiry_recovery_discovers_provider_debit_without_voiding_twice() {
        let Some(db) = connect_test_database("topup_expiry_crash_recovery").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let now = Utc.with_ymd_and_hms(2026, 8, 21, 0, 0, 0).unwrap();
        let paid_at = now - Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS + 1);
        let operation_id = "expiry-operation-recover";
        let operation = PurchasedCreditExpiryOperation {
            provider_targeted: false,
            operation_id: operation_id.to_string(),
            processing_token: "dead-process".to_string(),
            lease_until: now - Duration::seconds(1),
            amount: crate::models::credits::Credits::from_micros(3_000_000),
            items: vec![PurchasedCreditExpiryItem {
                transferred_lot_id: None,
                lago_purchase_transaction_id: "purchase-recover".to_string(),
                reference_id: "topup-recover".to_string(),
                amount: crate::models::credits::Credits::from_micros(3_000_000),
                settled_at: paid_at,
            }],
            dispatch_attempts: 0,
            processing_lease_until: None,
            processing_lease_token: None,
            dispatch_started_at: None,
            unresolved_reported_at: None,
            lago_void_transaction_id: None,
            wallet_balance_applied: false,
            history_applied: false,
            created_at: now - Duration::minutes(5),
            updated_at: now - Duration::minutes(5),
        };
        db.collection::<BillingWallet>(BILLING_WALLETS)
            .insert_one(BillingWallet {
                snapshot_generation: 0,
                tax_generation: 0,
                stripe_enrollment: None,
                tax_guard_token: None,
                id: "wallet-recover".to_string(),
                owner_id: "owner-recover".to_string(),
                lago_customer_id: "customer-recover".to_string(),
                lago_wallet_id: Some("lago-wallet-1".to_string()),
                lago_subscription_id: Some("subscription-recover".to_string()),
                plan_kind: PlanKind::Prepaid,
                balance_credits: crate::models::credits::Credits::from_whole(10),
                reserved_credits: crate::models::credits::Credits::from_whole(0),
                pending_lago_debits: crate::models::credits::Credits::from_whole(0),
                pending_topup_expiry_credits: crate::models::credits::Credits::from_whole(3),
                pending_transfer_out_credits: crate::models::credits::Credits::ZERO,
                active_wallet_transfer: None,
                has_payment_instrument: false,
                overdraft_cap_credits: crate::models::credits::Credits::from_whole(0),
                suspended: false,
                collection_state: CollectionState::Good,
                topup_expiry_checked_at: None,
                active_topup_expiry: Some(operation),
                balance_synced_at: now - Duration::minutes(5),
                created_at: paid_at,
                updated_at: now - Duration::minutes(5),
            })
            .await
            .expect("insert recovering wallet");
        let mut recovered_transaction = transaction("void-recovered", 0, None, now);
        recovered_transaction.status = "settled".to_string();
        recovered_transaction.transaction_status = "voided".to_string();
        recovered_transaction.transaction_type = "outbound".to_string();
        recovered_transaction.name = Some(purchased_credit_expiry_transaction_name(operation_id));
        let lago = ExpiryLago {
            targeted: None,
            transaction: recovered_transaction,
            current_usage_cents: 0,
            void_calls: AtomicUsize::new(0),
            reserve_before_return: None,
            reservation_applied: AtomicBool::new(false),
        };
        let expired = expire_purchased_credits(&db, &lago, now)
            .await
            .expect("recover purchased-credit expiry");
        let wallet = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! { "_id": "wallet-recover" })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let ledger = db
            .collection::<BillingLedgerEntry>(BILLING_LEDGER)
            .find_one(doc! { "reference_id": "topup-recover" })
            .await
            .expect("find recovery ledger")
            .expect("recovery ledger exists");
        assert_eq!(expired, 1);
        assert_eq!(lago.void_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            wallet.balance_credits,
            crate::models::credits::Credits::from_whole(7)
        );
        assert_eq!(
            wallet.pending_topup_expiry_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert!(wallet.active_topup_expiry.is_none());
        assert_eq!(ledger.transaction_id.as_deref(), Some("void-recovered"));
    }
    #[tokio::test]
    async fn expiry_recomputes_when_a_request_reserves_during_provider_read() {
        let Some(db) = connect_test_database("topup_expiry_reservation_race").await else {
            return;
        };
        let now = Utc.with_ymd_and_hms(2026, 8, 21, 0, 0, 0).unwrap();
        let paid_at = now - Duration::days(PURCHASED_CREDIT_LIFETIME_DAYS + 1);
        db.collection::<BillingWallet>(BILLING_WALLETS)
            .insert_one(BillingWallet {
                snapshot_generation: 0,
                tax_generation: 0,
                stripe_enrollment: None,
                tax_guard_token: None,
                id: "wallet-race".to_string(),
                owner_id: "owner-race".to_string(),
                lago_customer_id: "customer-race".to_string(),
                lago_wallet_id: Some("lago-wallet-race".to_string()),
                lago_subscription_id: Some("subscription-race".to_string()),
                plan_kind: PlanKind::Prepaid,
                balance_credits: crate::models::credits::Credits::from_whole(3),
                reserved_credits: crate::models::credits::Credits::from_whole(0),
                pending_lago_debits: crate::models::credits::Credits::from_whole(0),
                pending_topup_expiry_credits: crate::models::credits::Credits::from_whole(0),
                pending_transfer_out_credits: crate::models::credits::Credits::ZERO,
                active_wallet_transfer: None,
                has_payment_instrument: false,
                overdraft_cap_credits: crate::models::credits::Credits::from_whole(0),
                suspended: false,
                collection_state: CollectionState::Good,
                topup_expiry_checked_at: None,
                active_topup_expiry: None,
                balance_synced_at: now,
                created_at: paid_at,
                updated_at: now,
            })
            .await
            .expect("insert wallet");
        let lago = ExpiryLago {
            targeted: None,
            transaction: transaction("purchase-race", 3_000_000, Some(3_000_000), paid_at),
            current_usage_cents: 0,
            void_calls: AtomicUsize::new(0),
            reserve_before_return: Some((db.clone(), "wallet-race".to_string())),
            reservation_applied: AtomicBool::new(false),
        };
        let expired = expire_purchased_credits(&db, &lago, now)
            .await
            .expect("run expiry sweep");
        let wallet = db
            .collection::<BillingWallet>(BILLING_WALLETS)
            .find_one(doc! { "_id": "wallet-race" })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        assert_eq!(expired, 0);
        assert_eq!(lago.void_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(1)
        );
        assert_eq!(
            wallet.pending_topup_expiry_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert!(wallet.active_topup_expiry.is_none());
    }
}

#[cfg(test)]
mod dispatch_tests;

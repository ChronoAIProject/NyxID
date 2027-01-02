use super::recovery_batch::{self, Failures};
use crate::mw::request_trace::model::Admission as BillingPhase;
use std::collections::HashMap;
mod dead_letters;

use crate::models::credits::Credits;

use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, Bson, Document, doc};
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};

use crate::errors::{AppError, AppResult};
use crate::models::billing_rate_cache::{BillingRateCache, COLLECTION_NAME as BILLING_RATE_CACHE};
use crate::models::billing_wallet::{BillingWallet, COLLECTION_NAME as BILLING_WALLET};
use crate::models::service_billing::BillingMetric;
use crate::models::usage_meter::{
    AllowanceReservationAllocation, BillingLayer, COLLECTION_NAME as USAGE_METER,
    GrantReservationAllocation, UsageMeterRow, UsageStatus,
};

use super::lago_client::{Entitlement, LagoApi};
use super::route_context::BillingRouteContext;

const RECOVERY_BATCH_SIZE: i64 = 100;
const SETTLEMENT_STRANDED_AFTER_SECS: i64 = 30;
const SETTLEMENT_RETRY_BASE_SECS: i64 = 30;
const SETTLEMENT_RETRY_MAX_SECS: i64 = 30 * 60;
const SETTLEMENT_CLAIM_LEASE_SECS: i64 = 60;
pub(crate) const MAX_SETTLEMENT_ATTEMPTS: i32 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettlementRecoveryStats {
    pub recovered: u64,
    pub retried: u64,
    pub dead_lettered: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettlementFailureDisposition {
    RetryScheduled(i32),
    DeadLettered(i32),
    Unchanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerReservation {
    pub country_tax_required: bool,
    pub layer: BillingLayer,
    pub metric: crate::models::service_billing::BillingMetric,
    pub lago_metric_code: String,
    pub estimated_quantity: i64,
    pub credits_per_unit_micros: i64,
    pub credits_per_unit_pico: Option<i64>,
    pub reserved_credits: Credits,
    pub allowance_reservations: Vec<AllowanceReservationAllocation>,
    pub grant_reservations: Vec<GrantReservationAllocation>,
    pub tax_cache_ttl_secs: u64,
    pub applied_tax: Option<crate::models::billing_tax_profile::AppliedUsageTax>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BillingReservation {
    pub owner_id: String,
    pub wallet_id: String,
    pub total_reserved_credits: Credits,
    pub layers: Vec<LayerReservation>,
}

// Flag-off compatibility entrypoint retained for existing behavioral fixtures.
#[cfg(test)]
pub async fn gate_and_reserve(
    db: &mongodb::Database,
    lago: Option<&dyn LagoApi>,
    ctx: &BillingRouteContext,
    billing_fail_closed: bool,
    rate_cache_ttl_secs: u64,
) -> AppResult<Option<BillingReservation>> {
    gate_and_reserve_with_country(
        db,
        lago,
        ctx,
        billing_fail_closed,
        rate_cache_ttl_secs,
        false,
    )
    .await
}
#[cfg(test)]
pub async fn gate_and_reserve_with_country(
    db: &mongodb::Database,
    lago: Option<&dyn LagoApi>,
    ctx: &BillingRouteContext,
    billing_fail_closed: bool,
    rate_cache_ttl_secs: u64,
    country_tax_required: bool,
) -> AppResult<Option<BillingReservation>> {
    gate_and_reserve_with_wallet(
        db,
        lago,
        ctx,
        billing_fail_closed,
        rate_cache_ttl_secs,
        country_tax_required,
        None,
    )
    .await
}

pub(super) async fn gate_and_reserve_with_wallet(
    db: &mongodb::Database,
    lago: Option<&dyn LagoApi>,
    ctx: &BillingRouteContext,
    billing_fail_closed: bool,
    rate_cache_ttl_secs: u64,
    country_tax_required: bool,
    charging_wallet: Option<BillingWallet>,
) -> AppResult<Option<BillingReservation>> {
    if !ctx.has_billable_layers() {
        return Ok(None);
    }
    if billing_fail_closed {
        return Err(AppError::BillingProviderUnavailable(
            "billing fail-closed override is enabled".to_string(),
        ));
    }

    // Resale-only requests may not have loaded a platform wallet. Funding
    // always rechecks the wallet and expected subscription in its transaction.
    let wallet = match charging_wallet {
        Some(wallet) => wallet,
        None => {
            let Some(wallet) = BillingPhase::Wallet
                .measure(super::provisioning::get_wallet(db, &ctx.billing_owner_id))
                .await?
            else {
                if ctx.workspace.is_some() {
                    let error =
                        AppError::BillingNotConfigured("Organization wallet is missing".into());
                    Box::pin(crate::services::guild::credit::wallet_refusal(
                        db, ctx, &error,
                    ))
                    .await?;
                    return Err(error);
                }
                return Ok(None);
            };
            wallet
        }
    };

    if wallet.is_suspended() && ctx.cleanup.is_none() {
        if ctx.workspace.is_some() {
            Box::pin(crate::services::guild::credit::wallet_refusal(
                db,
                ctx,
                &AppError::WalletSuspended,
            ))
            .await?;
        }
        return Err(AppError::WalletSuspended);
    }
    if ctx.workspace.is_some()
        && wallet
            .lago_subscription_id
            .as_deref()
            .is_none_or(str::is_empty)
    {
        let error = AppError::BillingNotConfigured("Organization subscription is missing".into());
        Box::pin(crate::services::guild::credit::wallet_refusal(
            db, ctx, &error,
        ))
        .await?;
        return Err(error);
    }
    let Some(subscription_id) = wallet.lago_subscription_id.as_deref() else {
        tracing::warn!(
            owner_id = %ctx.billing_owner_id,
            "Billing subscription is missing; continuing without reservation"
        );
        return Ok(None);
    };
    let Some(lago) = lago else {
        tracing::warn!("Lago client is not configured; continuing without billing reservation");
        return Ok(None);
    };
    super::exact_migration::require_ready(db).await?;
    let entitlements = BillingPhase::Entitlements
        .measure(lago.admission_entitlements(&ctx.billing_owner_id, subscription_id))
        .await
        .map_err(|error| {
            tracing::warn!(
                owner_id = %ctx.billing_owner_id,
                subscription_id,
                error = %error,
                "Billing entitlement lookup failed closed"
            );
            if ctx.workspace.is_some() || ctx.cleanup.is_some() {
                AppError::BillingProviderUnavailable("Billing entitlement unavailable".into())
            } else {
                AppError::PlanEntitlementRequired(
                    "billing entitlement could not be verified".to_string(),
                )
            }
        })?;
    if !is_entitled(ctx, &entitlements) {
        return Err(AppError::PlanEntitlementRequired(
            "owner plan does not include this service".to_string(),
        ));
    }

    let mut layers = BillingPhase::Rates
        .measure(estimate_layer_reservations(db, ctx, rate_cache_ttl_secs))
        .await?;
    for layer in &mut layers {
        layer.country_tax_required = country_tax_required;
    }
    // Best effort before the transaction: benefit-only admissions must survive
    // tax provider outages. Wallet funding checks freshness in the transaction.
    if wallet.stripe_enrollment.is_some() {
        let _ = BillingPhase::Period
            .measure(super::purchases::ensure_usage_period(db, lago, &wallet))
            .await;
    }
    let _ = BillingPhase::Tax
        .measure(super::taxes::ensure_fresh(
            db,
            lago,
            &wallet,
            rate_cache_ttl_secs,
        ))
        .await;
    let need = ctx
        .workspace
        .as_ref()
        .map(|_| crate::services::guild::credit::Need::new(ctx, &layers));
    let result = if ctx.managed_admission.is_some() {
        crate::services::managed_execution_service::validate_reserved_rates(ctx, &layers)?;
        super::funding::reserve_and_open_managed(db, ctx, &wallet, layers).await
    } else if ctx.public_admission.is_some() {
        super::funding::reserve_and_open_public(db, ctx, &wallet, layers).await
    } else if ctx.pool_attempt.is_some() {
        super::funding::reserve_and_open_pool(db, ctx, &wallet, layers).await
    } else {
        super::funding::reserve_and_open_ordinary(db, ctx, &wallet, layers).await
    };
    let result=match result {
        Err(e) if (ctx.workspace.is_some() || ctx.cleanup.is_some()) && super::taxes::needs_refresh(&e)=>Err(AppError::BillingProviderUnavailable("Tax information unavailable".into())),
        Err(AppError::BillingProviderUnavailable(_)) if ctx.workspace.is_some() && country_tax_required &&
            db.collection::<mongodb::bson::Document>(crate::models::billing_profile::COLLECTION_NAME)
            .find_one(mongodb::bson::doc!{"owner_id":&ctx.billing_owner_id,"address.country":{"$type":"string","$ne":""}}).projection(mongodb::bson::doc!{"_id":1}).await?.is_none()=>
            Err(AppError::BillingNotConfigured("Billing country is missing".into())),
        other=>other,
    };
    if let (Err(error), Some(need)) = (&result, need.as_ref()) {
        // The failed transaction has aborted. Never touch a wallet to record a wait.
        Box::pin(crate::services::guild::credit::refusal(
            db,
            ctx,
            error,
            Some(need),
        ))
        .await?;
    }
    result.map(Some)
}

#[cfg(test)]
pub async fn try_reserve_prepaid(
    db: &mongodb::Database,
    owner_id: &str,
    credits: Credits,
) -> AppResult<Option<BillingWallet>> {
    if credits <= Credits::ZERO {
        return db
            .collection::<BillingWallet>(BILLING_WALLET)
            .find_one(doc! { "owner_id": owner_id, "suspended": false })
            .await
            .map_err(Into::into);
    }

    let now = Utc::now();
    let maximum_existing_hold =
        Credits::from_pico(crate::models::credits::MAX_PICO)?.checked_sub(credits)?;
    db.collection::<BillingWallet>(BILLING_WALLET)
        .find_one_and_update(
            doc! {
                "owner_id": owner_id,
                "suspended": false,
                "reserved_credits": { "$lte": maximum_existing_hold },
                "$expr": {
                    "$gte": [
                        {
                            "$subtract": [
                                {
                                    "$subtract": [
                                        "$balance_credits",
                                        "$reserved_credits"
                                    ]
                                },
                                {
                                    "$add": [
                                        "$pending_lago_debits",
                                        { "$ifNull": ["$pending_topup_expiry_credits", 0_i64] },
                                        { "$ifNull": ["$pending_transfer_out_credits", 0_i64] }
                                    ]
                                }
                            ]
                        },
                        credits
                    ]
                },
            },
            doc! {
                "$inc": { "reserved_credits": credits },
                "$set": { "updated_at": bson::DateTime::from_chrono(now) },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await
        .map_err(Into::into)
}

#[cfg(test)]
pub async fn release_wallet_hold(
    db: &mongodb::Database,
    owner_id: &str,
    credits: Credits,
) -> AppResult<()> {
    if credits <= Credits::ZERO {
        return Ok(());
    }

    db.collection::<BillingWallet>(BILLING_WALLET)
        .update_one(
            doc! {
                "owner_id": owner_id,
                "$expr": { "$gte": [ "$reserved_credits", credits ] },
            },
            doc! {
                "$inc": { "reserved_credits": -credits },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
            },
        )
        .await?;
    Ok(())
}

pub async fn apply_settlement_for_row(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    actual_credits: Credits,
) -> AppResult<bool> {
    let _turn = match row.wallet_id.as_deref() {
        Some(wallet) => Some(super::contention::wallet_turn(db, wallet).await),
        None => None,
    };
    let usage_rows = db.collection::<UsageMeterRow>(USAGE_METER);
    if row.released {
        if let Some(wallet_id) = row.wallet_id.as_deref() {
            clear_wallet_settlement_lock_any_state(db, wallet_id, &row.billing_owner_id, &row.id)
                .await?;
        }
        return Ok(false);
    }

    // Machine runs are admitted only against finite, fully funded windows.
    // Never turn a larger measured quantity or a corrupt funding split into
    // wallet debt, including when a later top-up made funds available.
    if row.metric.is_runtime_allocation()
        && (actual_credits < Credits::ZERO || actual_credits > row.reserved_credits)
    {
        return Err(AppError::Internal(
            "Machine runtime settlement exceeds its reserved wallet funds".into(),
        ));
    }

    if usage_rows
        .count_documents(doc! { "_id": &row.id, "released": false })
        .await?
        == 0
    {
        if let Some(wallet_id) = row.wallet_id.as_deref() {
            clear_wallet_settlement_lock_any_state(db, wallet_id, &row.billing_owner_id, &row.id)
                .await?;
        }
        return Ok(false);
    }

    if let Some(wallet_id) = row.wallet_id.as_deref() {
        let lock = WalletSettlementLock {
            row_id: row.id.clone(),
            reserved_credits: row.reserved_credits.max(Credits::ZERO),
            actual_credits: actual_credits.max(Credits::ZERO),
            applied: false,
        };
        if lock.reserved_credits > Credits::ZERO || lock.actual_credits > Credits::ZERO {
            ensure_wallet_settlement_lock(db, wallet_id, &row.billing_owner_id, &lock).await?;
            if usage_rows
                .count_documents(doc! { "_id": &row.id, "released": false })
                .await?
                == 0
            {
                clear_wallet_settlement_lock_any_state(
                    db,
                    wallet_id,
                    &row.billing_owner_id,
                    &row.id,
                )
                .await?;
                return Ok(false);
            }
            #[cfg(test)]
            crate::billing_integration_tests::hold_release::point(
                crate::billing_integration_tests::hold_release::Phase::WalletLocked,
            )
            .await;
            apply_wallet_settlement_lock(db, wallet_id, &row.billing_owner_id, &lock).await?;
            #[cfg(test)]
            crate::billing_integration_tests::hold_release::point(
                crate::billing_integration_tests::hold_release::Phase::WalletApplied,
            )
            .await;
        }
    }

    if row.wallet_id.is_some() {
        super::ledger::record_usage_settled(db, row, actual_credits).await?;
    }
    let update = usage_rows
        .update_one(
            doc! {
                "_id": &row.id,
                "status": { "$in": ["finalized", "failed"] },
                "released": false,
            },
            doc! {
                "$set": {
                    "status": "finalized",
                    "released": true,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$unset": {
                    "settlement_next_retry_at": "",
                    "last_error": "",
                },
            },
        )
        .await?;
    if update.matched_count == 0 {
        let released = usage_rows
            .count_documents(doc! { "_id": &row.id, "released": true })
            .await?
            > 0;
        if !released {
            return Err(AppError::Internal(format!(
                "billing settlement could not complete usage row {}",
                row.id
            )));
        }
    }
    if let Some(wallet_id) = row.wallet_id.as_deref() {
        #[cfg(test)]
        crate::billing_integration_tests::hold_release::point(
            crate::billing_integration_tests::hold_release::Phase::WalletReleased,
        )
        .await;
        clear_wallet_settlement_lock(db, wallet_id, &row.billing_owner_id, &row.id).await?;
    }
    Ok(update.modified_count > 0)
}

// Bounded crash bridge for one in-flight wallet settlement. Settled history
// remains on the usage row's `released` transition, not in the wallet document.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WalletSettlementLock {
    row_id: String,
    reserved_credits: Credits,
    actual_credits: Credits,
    applied: bool,
}

impl WalletSettlementLock {
    fn document(&self, applied: bool) -> Document {
        doc! {
            "row_id": &self.row_id,
            "reserved_credits": self.reserved_credits,
            "actual_credits": self.actual_credits,
            "applied": applied,
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        }
    }
}

async fn ensure_wallet_settlement_lock(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
    lock: &WalletSettlementLock,
) -> AppResult<()> {
    let wallets = db.collection::<Document>(BILLING_WALLET);
    let mut budget = super::contention::Budget::new();
    loop {
        let update = wallets
            .update_one(
                doc! {
                    "_id": wallet_id,
                    "owner_id": owner_id,
                    "$or": [
                        { "active_settlement": { "$exists": false } },
                        { "active_settlement": null },
                    ],
                },
                doc! {
                    "$set": {
                        "active_settlement": lock.document(false),
                        "updated_at": bson::DateTime::from_chrono(Utc::now()),
                    },
                },
            )
            .await?;
        if update.matched_count == 1 {
            return Ok(());
        }

        if let Some(active) = load_wallet_settlement_lock(db, wallet_id, owner_id).await? {
            if active.row_id == lock.row_id {
                return Ok(());
            }
            if let Err(error) =
                complete_wallet_settlement_lock(db, wallet_id, owner_id, &active).await
            {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                tracing::debug!("Wallet settlement helper is waiting for its owner");
            } else {
                // The helper cleared an operation. Compete for the free slot
                // immediately, retaining the same attempt and deadline limits.
                if budget.retry_immediately() {
                    continue;
                }
                break;
            }
        }
        if !budget.retry().await {
            break;
        }
    }

    Err(super::recovery_batch::waiting(AppError::Internal(format!(
        "billing wallet settlement lock busy for wallet {wallet_id}"
    ))))
}

/// Finish only the admission owner's durable wallet operation. Call outside
/// admission transactions so the retry sees its committed exact counters.
pub(super) async fn finish_wallet_settlement(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
) -> AppResult<()> {
    if let Some(lock) = load_wallet_settlement_lock(db, wallet_id, owner_id).await? {
        complete_wallet_settlement_lock(db, wallet_id, owner_id, &lock).await?;
    }
    Ok(())
}

async fn complete_wallet_settlement_lock(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
    lock: &WalletSettlementLock,
) -> AppResult<()> {
    apply_wallet_settlement_lock(db, wallet_id, owner_id, lock).await?;
    let row = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find_one(doc! { "_id": &lock.row_id })
        .await?
        .ok_or_else(|| AppError::Internal("usage row missing for ledger".into()))?;
    super::ledger::record_usage_settled(db, &row, lock.actual_credits).await?;
    let update = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! {
                "_id": &lock.row_id,
                "status": { "$in": ["finalized", "failed"] },
                "released": false,
            },
            doc! {
                "$set": {
                    "status": "finalized",
                    "released": true,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$unset": {
                    "settlement_next_retry_at": "",
                    "last_error": "",
                },
            },
        )
        .await?;

    if update.matched_count == 0 {
        let released = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! { "_id": &lock.row_id, "released": true })
            .await?
            > 0;
        if !released {
            return Err(super::recovery_batch::waiting(AppError::Internal(format!(
                "billing wallet settlement lock references unfinished usage row {}",
                lock.row_id
            ))));
        }
    }

    clear_wallet_settlement_lock(db, wallet_id, owner_id, &lock.row_id).await
}

async fn apply_wallet_settlement_lock(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
    lock: &WalletSettlementLock,
) -> AppResult<()> {
    if lock.applied {
        return Ok(());
    }

    // The active lock excludes every other balance writer. Check the exact
    // arithmetic before MongoDB's Decimal128 $inc can round an overflow.
    if let Some(wallet) = db
        .collection::<BillingWallet>(BILLING_WALLET)
        .find_one(doc! {
            "_id": wallet_id,
            "owner_id": owner_id,
            "active_settlement.row_id": &lock.row_id,
            "active_settlement.applied": false,
        })
        .await?
    {
        wallet
            .pending_lago_debits
            .checked_add(lock.actual_credits)?;
        wallet.reserved_credits.checked_sub(lock.reserved_credits)?;
    }
    let wallets = db.collection::<Document>(BILLING_WALLET);
    let update = wallets
        .update_one(
            doc! {
                "_id": wallet_id,
                "owner_id": owner_id,
                "active_settlement.row_id": &lock.row_id,
                "active_settlement.applied": false,
            },
            doc! {
                "$inc": {
                    "reserved_credits": -lock.reserved_credits,
                    "pending_lago_debits": lock.actual_credits,
                },
                "$set": {
                    "active_settlement.applied": true,
                    "active_settlement.updated_at": bson::DateTime::from_chrono(Utc::now()),
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
            },
        )
        .await?;
    if update.matched_count == 1 {
        return Ok(());
    }

    let already_applied = load_wallet_settlement_lock(db, wallet_id, owner_id)
        .await?
        .is_some_and(|active| active.row_id == lock.row_id && active.applied);
    if already_applied {
        return Ok(());
    }

    let already_released = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .count_documents(doc! { "_id": &lock.row_id, "released": true })
        .await?
        > 0;
    if already_released {
        return Ok(());
    }

    Err(AppError::Internal(format!(
        "billing wallet settlement lock missing for usage row {}",
        lock.row_id
    )))
}

async fn clear_wallet_settlement_lock(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
    row_id: &str,
) -> AppResult<()> {
    db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {
                "_id": wallet_id,
                "owner_id": owner_id,
                "active_settlement.row_id": row_id,
                "active_settlement.applied": true,
            },
            doc! {
                "$unset": { "active_settlement": "" },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
            },
        )
        .await?;
    Ok(())
}

async fn clear_wallet_settlement_lock_any_state(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
    row_id: &str,
) -> AppResult<()> {
    db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {
                "_id": wallet_id,
                "owner_id": owner_id,
                "active_settlement.row_id": row_id,
            },
            doc! {
                "$unset": { "active_settlement": "" },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
            },
        )
        .await?;
    Ok(())
}

async fn load_wallet_settlement_lock(
    db: &mongodb::Database,
    wallet_id: &str,
    owner_id: &str,
) -> AppResult<Option<WalletSettlementLock>> {
    let wallet = db
        .collection::<Document>(BILLING_WALLET)
        .find_one(doc! { "_id": wallet_id, "owner_id": owner_id })
        .await?
        .ok_or_else(|| {
            AppError::Internal(format!(
                "billing wallet {wallet_id} missing for owner {owner_id}"
            ))
        })?;
    parse_wallet_settlement_lock(&wallet)
}

fn parse_wallet_settlement_lock(wallet: &Document) -> AppResult<Option<WalletSettlementLock>> {
    let Some(value) = wallet.get("active_settlement") else {
        return Ok(None);
    };
    if matches!(value, Bson::Null) {
        return Ok(None);
    }
    let lock = value.as_document().ok_or_else(|| {
        AppError::Internal("billing wallet settlement lock is malformed".to_string())
    })?;
    let row_id = lock
        .get_str("row_id")
        .map_err(|_| {
            AppError::Internal("billing wallet settlement lock has no row_id".to_string())
        })?
        .to_string();
    Ok(Some(WalletSettlementLock {
        row_id,
        reserved_credits: Credits::from_bson(
            lock.get("reserved_credits")
                .cloned()
                .ok_or(crate::models::credits::CreditsError)?,
            crate::models::credits::SCALE,
        )?
        .max(Credits::ZERO),
        actual_credits: Credits::from_bson(
            lock.get("actual_credits")
                .cloned()
                .ok_or(crate::models::credits::CreditsError)?,
            crate::models::credits::SCALE,
        )?
        .max(Credits::ZERO),
        applied: lock.get_bool("applied").unwrap_or(false),
    }))
}

/// Settle a finalized row through the bounded wallet lock.
///
/// The money move is guarded by `active_settlement`, then the usage row's
/// `released:false -> released:true` transition is completed on the same path
/// used by recovery. This avoids both double-debit replay and lost debit if the
/// process stops after the wallet update but before the row marker is written.
pub async fn claim_released_and_settle(
    db: &mongodb::Database,
    row: &UsageMeterRow,
) -> AppResult<bool> {
    if super::stuck_requests::holdless::marked(row) {
        return super::stuck_requests::holdless::release(db, row).await;
    }
    if row.wallet_id.is_some() {
        super::exact_migration::require_ready(db).await?;
    }
    let funding = super::funding::settle_usage_funding(db, row).await?;
    apply_settlement_for_row(db, row, funding.wallet_charge_credits).await
}

pub(crate) async fn record_settlement_failure(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    now: chrono::DateTime<Utc>,
) -> AppResult<SettlementFailureDisposition> {
    let next_attempt = row.settlement_attempts.saturating_add(1);
    if next_attempt >= MAX_SETTLEMENT_ATTEMPTS {
        if finish_applied_lock_before_dead_letter(db, row).await? {
            return Ok(SettlementFailureDisposition::Unchanged);
        }

        let updated = update_settlement_failure(db, row, now, "dead_letter", None).await?;
        if updated {
            tracing::warn!(
                row_id = %row.id,
                transaction_id = %row.transaction_id,
                settlement_attempts = next_attempt,
                quantity = row.quantity.unwrap_or(0),
                "Billing settlement moved to dead letter"
            );
            return Ok(SettlementFailureDisposition::DeadLettered(next_attempt));
        }
        return Ok(SettlementFailureDisposition::Unchanged);
    }

    let next_retry_at = now + settlement_retry_backoff(next_attempt);
    let updated = update_settlement_failure(db, row, now, "failed", Some(next_retry_at)).await?;
    if updated {
        tracing::warn!(
            row_id = %row.id,
            transaction_id = %row.transaction_id,
            settlement_attempts = next_attempt,
            quantity = row.quantity.unwrap_or(0),
            "Billing settlement failed; retry scheduled"
        );
        Ok(SettlementFailureDisposition::RetryScheduled(next_attempt))
    } else {
        Ok(SettlementFailureDisposition::Unchanged)
    }
}

async fn update_settlement_failure(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    now: chrono::DateTime<Utc>,
    status: &str,
    next_retry_at: Option<chrono::DateTime<Utc>>,
) -> AppResult<bool> {
    let last_error = if status == "dead_letter" {
        "billing settlement retries exhausted"
    } else {
        "billing settlement failed"
    };
    let mut set = doc! {
        "status": status,
        "last_error": last_error,
        "updated_at": bson::DateTime::from_chrono(now),
    };
    if let Some(next_retry_at) = next_retry_at {
        set.insert(
            "settlement_next_retry_at",
            bson::DateTime::from_chrono(next_retry_at),
        );
    }
    let mut update = doc! {
        "$set": set,
        "$inc": { "settlement_attempts": 1 },
    };
    if next_retry_at.is_none() {
        update.insert("$unset", doc! { "settlement_next_retry_at": "" });
    }

    let result = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! {
                "_id": &row.id,
                "status": { "$in": ["finalized", "failed"] },
                "released": false,
                "$and": [settlement_attempt_filter(row.settlement_attempts)],
            },
            update,
        )
        .await?;
    Ok(result.modified_count == 1)
}

fn settlement_retry_backoff(attempt: i32) -> Duration {
    let exponent = u32::try_from(attempt.saturating_sub(1))
        .unwrap_or(0)
        .min(10);
    let seconds = SETTLEMENT_RETRY_BASE_SECS
        .saturating_mul(1_i64 << exponent)
        .min(SETTLEMENT_RETRY_MAX_SECS);
    Duration::seconds(seconds)
}

fn settlement_attempt_filter(expected: i32) -> Document {
    if expected == 0 {
        doc! {
            "$or": [
                { "settlement_attempts": 0 },
                { "settlement_attempts": { "$exists": false } },
            ]
        }
    } else {
        doc! { "settlement_attempts": expected }
    }
}

async fn finish_applied_lock_before_dead_letter(
    db: &mongodb::Database,
    row: &UsageMeterRow,
) -> AppResult<bool> {
    let Some(wallet_id) = row.wallet_id.as_deref() else {
        return Ok(false);
    };
    let Some(wallet) = db
        .collection::<Document>(BILLING_WALLET)
        .find_one(doc! { "_id": wallet_id, "owner_id": &row.billing_owner_id })
        .await?
    else {
        return Ok(false);
    };
    let Some(lock) = parse_wallet_settlement_lock(&wallet)? else {
        return Ok(false);
    };
    if lock.row_id != row.id {
        return Ok(false);
    }
    if lock.applied {
        complete_wallet_settlement_lock(db, wallet_id, &row.billing_owner_id, &lock).await?;
        return Ok(true);
    }
    clear_wallet_settlement_lock_any_state(db, wallet_id, &row.billing_owner_id, &row.id).await?;
    Ok(false)
}

pub async fn release_unforwarded_rows(
    db: &mongodb::Database,
    billing_request_id: &str,
    terminal_status: UsageStatus,
    reason: Option<&str>,
) -> AppResult<u64> {
    let mut cursor = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find(doc! {
            "billing_request_id": billing_request_id,
            "forwarded": false,
            "status": "reserved",
            "released": false,
        })
        .await?;
    let mut released_count = 0;
    while let Some(row) = cursor.try_next().await? {
        if release_one_unforwarded_row(db, &row, terminal_status, reason).await? {
            released_count += 1;
        }
    }
    Ok(released_count)
}

pub async fn abandon_stale_unforwarded(
    db: &mongodb::Database,
    cutoff: chrono::DateTime<Utc>,
) -> AppResult<u64> {
    let mut cursor = db
        .collection::<Document>(USAGE_METER)
        .find(doc! {
            "status": "reserved",
            "forwarded": false,
            "released": false,
            "metric": { "$nin": BillingMetric::ALL.into_iter().filter(|metric| metric.is_runtime_allocation()).map(BillingMetric::as_str).collect::<Vec<_>>() },
            "updated_at": { "$lt": bson::DateTime::from_chrono(cutoff) },
            "managed_execution_id": { "$exists": false },
        })
        .await?;
    let mut rows = Vec::new();
    while let Some(row) = cursor.try_next().await? {
        rows.push(row);
    }

    let mut released_count = 0;
    let mut failures = Failures::default();
    for raw in rows {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        let result: AppResult<bool> = recovery_batch::work(async {
            let row = recovery_batch::decode(&raw)?;
            release_one_unforwarded_row(db, &row, UsageStatus::Abandoned, None).await
        })
        .await;
        match result {
            Ok(true) => released_count += 1,
            Ok(false) => {}
            Err(error) => failures.note(error),
        }
    }
    failures.finish(released_count)
}

pub async fn recover_retryable_settlements(
    db: &mongodb::Database,
) -> AppResult<SettlementRecoveryStats> {
    recover_retryable_settlements_at(db, Utc::now()).await
}

pub(crate) async fn recover_retryable_settlements_at(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<SettlementRecoveryStats> {
    let mut failures = Failures::default();
    failures.absorb(super::realtime_usage::recover_stale(db).await)?;
    failures.absorb(super::usage_checkpoint::recover_stale(db, now).await)?;
    failures.absorb(super::meter::recover_pending_resale_intents(db).await)?;

    let due = settlement_due_filter(now);
    let rows = settlement_batch(db, &due, recovery_batch::limit(RECOVERY_BATCH_SIZE)).await?;

    let mut stats = failures
        .absorb(dead_letters::recover_dead_letters(db).await)?
        .unwrap_or_default();
    for raw in rows {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        let result: AppResult<()> = recovery_batch::work(async {
            let row: UsageMeterRow = recovery_batch::decode(&raw)?;
            if row.settlement_attempts >= MAX_SETTLEMENT_ATTEMPTS {
                if mark_exhausted_settlement_dead_letter(db, &row, now).await? {
                    stats.dead_lettered += 1;
                }
                return Ok(());
            }

            let Some(claimed) = claim_due_settlement(db, &row, now, due.clone()).await? else {
                return Ok(());
            };
            match claim_released_and_settle(db, &claimed).await {
                Ok(true) => stats.recovered += 1,
                Ok(false) => {}
                Err(error) => {
                    if super::recovery_batch::is_wait(&error) {
                        return Err(error);
                    }
                    match record_settlement_failure(db, &claimed, now).await? {
                        SettlementFailureDisposition::RetryScheduled(_) => stats.retried += 1,
                        SettlementFailureDisposition::DeadLettered(_) => stats.dead_lettered += 1,
                        SettlementFailureDisposition::Unchanged => {}
                    }
                    return Err(error);
                }
            }
            Ok(())
        })
        .await;
        if let Err(error) = result {
            failures.note(error);
        }
    }
    failures.absorb(super::stuck_requests::recover(db).await)?;
    failures.finish(stats)
}

fn settlement_filter(mut due: Document) -> Document {
    due.insert("released", false);
    due.insert("quantity", doc! {"$ne":null});
    due
}

pub(crate) fn settlement_candidates(due: Document) -> Document {
    // Expose both leading keys of the retry index outside the deadline branches.
    let mut filter = settlement_filter(due);
    filter.insert("status", doc! {"$in":["failed","finalized"]});
    filter
}

pub(crate) async fn settlement_batch(
    db: &mongodb::Database,
    due: &Document,
    limit: i64,
) -> AppResult<Vec<Document>> {
    let meters = db.collection::<Document>(USAGE_METER);
    let sort = doc! {"settlement_next_retry_at":1,"finalized_at":1};
    let mut rows: Vec<Document> = meters
        .find(settlement_candidates(due.clone()))
        .sort(sort.clone())
        .limit(limit + 1)
        .await?
        .try_collect()
        .await?;
    // The indexed merge can interleave equal keys differently. Include the
    // first row outside the batch and defer ambiguous order to the old query.
    let ambiguous = rows.windows(2).any(|pair| {
        ["settlement_next_retry_at", "finalized_at"]
            .iter()
            .all(|key| match (pair[0].get(key), pair[1].get(key)) {
                (Some(Bson::DateTime(a)), Some(Bson::DateTime(b))) => a == b,
                (Some(Bson::DateTime(_)), None | Some(Bson::Null))
                | (None | Some(Bson::Null), Some(Bson::DateTime(_))) => false,
                _ => true,
            })
    });
    if ambiguous {
        return Ok(meters
            .find(settlement_filter(due.clone()))
            .sort(sort)
            .limit(limit)
            .await?
            .try_collect()
            .await?);
    }
    rows.truncate(limit as usize);
    Ok(rows)
}

fn settlement_due_filter(now: chrono::DateTime<Utc>) -> Document {
    let stranded_before = now - Duration::seconds(SETTLEMENT_STRANDED_AFTER_SECS);
    doc! {
        "$or": [
            {
                "status": "failed",
                "$or": [
                    { "settlement_next_retry_at": { "$lte": bson::DateTime::from_chrono(now) } },
                    { "settlement_next_retry_at": null },
                    { "settlement_next_retry_at": { "$exists": false } },
                ],
            },
            {
                "status": "finalized",
                "$or": [
                    { "finalized_at": { "$lte": bson::DateTime::from_chrono(stranded_before) } },
                    {
                        "finalized_at": null,
                        "updated_at": { "$lte": bson::DateTime::from_chrono(stranded_before) },
                    },
                ],
            },
        ]
    }
}

async fn claim_due_settlement(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    now: chrono::DateTime<Utc>,
    due: Document,
) -> AppResult<Option<UsageMeterRow>> {
    let lease_until = now + Duration::seconds(SETTLEMENT_CLAIM_LEASE_SECS);
    db.collection::<UsageMeterRow>(USAGE_METER)
        .find_one_and_update(
            doc! {
                "_id": &row.id,
                "released": false,
                "quantity": { "$ne": null },
                "$and": [due, settlement_attempt_filter(row.settlement_attempts)],
            },
            doc! {
                "$set": {
                    "status": "failed",
                    "settlement_next_retry_at": bson::DateTime::from_chrono(lease_until),
                    "updated_at": bson::DateTime::from_chrono(now),
                }
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await
        .map_err(Into::into)
}

async fn mark_exhausted_settlement_dead_letter(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    now: chrono::DateTime<Utc>,
) -> AppResult<bool> {
    if finish_applied_lock_before_dead_letter(db, row).await? {
        return Ok(false);
    }
    let result = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! {
                "_id": &row.id,
                "status": "failed",
                "released": false,
                "$and": [settlement_attempt_filter(row.settlement_attempts)],
            },
            doc! {
                "$set": {
                    "status": "dead_letter",
                    "last_error": "billing settlement retries exhausted",
                    "updated_at": bson::DateTime::from_chrono(now),
                },
                "$unset": { "settlement_next_retry_at": "" },
            },
        )
        .await?;
    if result.modified_count == 1 {
        tracing::warn!(
            row_id = %row.id,
            transaction_id = %row.transaction_id,
            settlement_attempts = row.settlement_attempts,
            quantity = row.quantity.unwrap_or(0),
            "Billing settlement moved to dead letter"
        );
    }
    Ok(result.modified_count == 1)
}

pub(crate) async fn estimate_layer_reservations(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    rate_cache_ttl_secs: u64,
) -> AppResult<Vec<LayerReservation>> {
    let mut reservations = Vec::new();

    let platform = ctx
        .platform_specs()
        .filter(|_| ctx.platform_billable)
        .map(|(metric, code)| (BillingLayer::Platform, metric, code));
    let resale = ctx.resale.iter().map(|spec| {
        (
            BillingLayer::Resale,
            spec.metric,
            spec.lago_metric_code.as_str(),
        )
    });
    let model = ctx.public_admission.as_ref().map(|a| a.model_id.as_str());
    let specs: Vec<_> = platform
        .chain(resale)
        .map(|(layer, metric, code)| {
            let free = ctx.model_tariff.as_ref().is_some_and(|t| {
                t.tariff()
                    .components
                    .iter()
                    .any(|c| c.lago_metric_code == code && c.explicit_free)
            });
            (layer, metric, code, free)
        })
        .collect();
    let paid: Vec<_> = specs
        .iter()
        .filter_map(|&(_, _, code, free)| (!free).then_some(code))
        .collect();
    let rates = if paid.len() > 1 {
        Some(find_component_rates(db, &paid, model).await?)
    } else {
        None
    };
    for (layer, metric, code, free) in specs {
        let rate = if free {
            BillingRateCache {
                id: BillingRateCache::cache_id(code, None),
                lago_metric_code: code.into(),
                model: None,
                credits_per_unit_micros: 0,
                credits_per_unit_pico: Some(0),
                synced_at: Utc::now(),
                retired_at: None,
            }
        } else {
            let rate = match &rates {
                Some(rows) => rows.get(code).cloned(),
                None => find_rate(db, code, model).await?,
            };
            validate_rate(
                rate,
                ctx.workspace.is_some() || ctx.cleanup.is_some(),
                code,
                rate_cache_ttl_secs,
            )?
        };
        let rate_pico =
            super::amounts::rate_pico(rate.credits_per_unit_pico, rate.credits_per_unit_micros);
        // Preserve the existing one-unit gate for standalone legacy charges
        // and resale. New component configurations estimate every platform unit.
        let estimated_quantity = if let Some(selected) = &ctx.model_tariff {
            let component = selected
                .tariff()
                .components
                .iter()
                .find(|c| c.lago_metric_code == code)
                .ok_or_else(|| super::model_tariffs::unavailable("missing_component"))?;
            if rate_pico
                != i128::from(
                    super::amounts::decimal_to_pico(&component.credits_per_unit)
                        .ok_or_else(|| super::model_tariffs::unavailable("invalid_rate"))?,
                )
            {
                return Err(super::model_tariffs::unavailable("rate_changed"));
            }
            ctx.model_component_ceiling(component)
        } else if !ctx.has_native_text_bound()
            && !ctx.has_llm_token_bound(metric)
            && (layer == BillingLayer::Resale
                || (ctx.platform_components.is_empty() && metric.is_legacy()))
        {
            1
        } else {
            ctx.estimated_quantity(metric)
        };
        reservations.push(LayerReservation {
            country_tax_required: false,
            layer,
            metric,
            lago_metric_code: code.to_string(),
            estimated_quantity,
            credits_per_unit_micros: rate.credits_per_unit_micros,
            credits_per_unit_pico: rate.credits_per_unit_pico,
            reserved_credits: super::amounts::cost(rate_pico, estimated_quantity)?,
            allowance_reservations: Vec::new(),
            grant_reservations: Vec::new(),
            tax_cache_ttl_secs: rate_cache_ttl_secs,
            applied_tax: None,
        });
    }

    Ok(reservations)
}

// Only fetch generic rows for missing model-specific prices. A stale or
// retired model price must fail validation, even if the generic price is fresh.
async fn find_component_rates(
    db: &mongodb::Database,
    codes: &[&str],
    model: Option<&str>,
) -> AppResult<HashMap<String, BillingRateCache>> {
    let mut rates = HashMap::<String, BillingRateCache>::new();
    // Map by the requested cache id, just like find_rate. A generic price
    // must never shadow a selected model price, regardless of cursor order.
    let mut scope = model;
    loop {
        let requested: HashMap<_, _> = codes
            .iter()
            .copied()
            .filter(|code| !rates.contains_key(*code))
            .map(|code| (BillingRateCache::cache_id(code, scope), code))
            .collect();
        if requested.is_empty() {
            break;
        }
        let ids: Vec<_> = requested.keys().cloned().collect();
        let mut rows = db
            .collection::<BillingRateCache>(BILLING_RATE_CACHE)
            .find(doc! {"_id": {"$in": ids}})
            .await?;
        while let Some(rate) = rows.try_next().await? {
            if let Some(&code) = requested.get(&rate.id) {
                rates.insert(code.to_owned(), rate);
            }
        }
        if scope.take().is_none() {
            break;
        }
    }
    Ok(rates)
}

pub(super) async fn fresh_rate(
    db: &mongodb::Database,
    lago_metric_code: &str,
    model: Option<&str>,
    rate_cache_ttl_secs: u64,
) -> AppResult<BillingRateCache> {
    checked_rate(db, false, lago_metric_code, model, rate_cache_ttl_secs).await
}

pub(crate) async fn checked_rate(
    db: &mongodb::Database,
    workspace: bool,
    lago_metric_code: &str,
    model: Option<&str>,
    rate_cache_ttl_secs: u64,
) -> AppResult<BillingRateCache> {
    validate_rate(
        find_rate(db, lago_metric_code, model).await?,
        workspace,
        lago_metric_code,
        rate_cache_ttl_secs,
    )
}

fn validate_rate(
    rate: Option<BillingRateCache>,
    workspace: bool,
    lago_metric_code: &str,
    rate_cache_ttl_secs: u64,
) -> AppResult<BillingRateCache> {
    let rate = rate.ok_or_else(|| {
        AppError::BillingNotConfigured(format!(
            "billing rate cache is missing for metric {lago_metric_code}"
        ))
    })?;
    if rate.retired_at.is_some() {
        return Err(AppError::BillingNotConfigured(format!(
            "billing rate is retired for metric {lago_metric_code}"
        )));
    }
    let max_age_secs = i64::try_from(rate_cache_ttl_secs).unwrap_or(i64::MAX);
    if rate.synced_at < Utc::now() - Duration::seconds(max_age_secs)
        || (workspace && rate.synced_at > Utc::now() + Duration::seconds(30))
    {
        if workspace {
            return Err(AppError::BillingProviderUnavailable(
                "Price refresh pending".into(),
            ));
        }
        return Err(AppError::BillingNotConfigured(format!(
            "billing rate cache is stale for metric {lago_metric_code}"
        )));
    }
    Ok(rate)
}

pub(crate) async fn find_rate(
    db: &mongodb::Database,
    lago_metric_code: &str,
    model: Option<&str>,
) -> AppResult<Option<BillingRateCache>> {
    let collection = db.collection::<BillingRateCache>(BILLING_RATE_CACHE);
    if let Some(model) = model
        && let Some(rate) = collection
            .find_one(doc! { "_id": BillingRateCache::cache_id(lago_metric_code, Some(model)) })
            .await?
    {
        return Ok(Some(rate));
    }
    collection
        .find_one(doc! { "_id": BillingRateCache::cache_id(lago_metric_code, None) })
        .await
        .map_err(Into::into)
}

async fn release_one_unforwarded_row(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    terminal_status: UsageStatus,
    reason: Option<&str>,
) -> AppResult<bool> {
    // A stale or failed HTTP caller is not proof that a Machine stopped.
    // Its dedicated evidence path finalizes even zero-quantity windows and
    // releases their funding through ordinary settlement after that proof.
    if row.metric.is_runtime_allocation() {
        return Ok(false);
    }
    let now = Utc::now();
    let mut set_doc = doc! {
        "status": bson::to_bson(&terminal_status)
            .unwrap_or_else(|_| bson::Bson::String("failed".to_string())),
        "released": true,
        "updated_at": bson::DateTime::from_chrono(now),
        "finalized_at": bson::DateTime::from_chrono(now),
    };
    if let Some(reason) = reason {
        set_doc.insert("last_error", reason);
    }

    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::BeforeTransaction,
    )
    .await;
    // The released marker is also the wallet hold's receipt. Commit both or
    // neither so an interrupted release remains discoverable by abandonment.
    let context = (db.clone(), row.id.clone(), set_doc);
    let claimed = crate::services::transaction_service::run_db_only(
        db,
        &context,
        |session, (db, row_id, set_doc)| {
            Box::pin(release_wallet_in_session(db, session, row_id, set_doc))
        },
    )
    .await?;
    let Some(claimed) = claimed else {
        return Ok(false);
    };
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::AfterCommit,
    )
    .await;
    // Benefit operations retain their own durable locks/history. A crash here
    // is picked up by funding::recover_terminal_releases.
    super::funding::release_usage_reservations(db, &claimed).await?;
    Ok(true)
}

async fn release_wallet_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    row_id: &str,
    set_doc: &Document,
) -> AppResult<Option<UsageMeterRow>> {
    let claimed = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find_one_and_update(
            doc! {
                "_id": row_id,
                "forwarded": false,
                "status": "reserved",
                "released": false,
                "metric": { "$nin": BillingMetric::ALL.into_iter().filter(|metric| metric.is_runtime_allocation()).map(BillingMetric::as_str).collect::<Vec<_>>() },
            },
            doc! { "$set": set_doc.clone() },
        )
        .return_document(ReturnDocument::Before)
        .session(&mut *session)
        .await?;
    let Some(claimed) = claimed else {
        return Ok(None);
    };
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::AfterMeter,
    )
    .await;
    return_wallet_reservation(db, session, &claimed).await?;
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::AfterWallet,
    )
    .await;
    Ok(Some(claimed))
}

pub(super) async fn return_wallet_reservation(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    claimed: &UsageMeterRow,
) -> AppResult<()> {
    if claimed.reserved_credits > Credits::ZERO {
        let released = db
            .collection::<BillingWallet>(BILLING_WALLET)
            .update_one(
                doc! {
                    "owner_id": &claimed.billing_owner_id,
                    "$expr": { "$gte": ["$reserved_credits", claimed.reserved_credits] },
                },
                doc! {
                    "$inc": { "reserved_credits": -claimed.reserved_credits },
                    "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
                },
            )
            .session(&mut *session)
            .await?;
        if released.matched_count != 1 {
            return Err(AppError::Internal(
                "Billing reservation wallet release failed".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn suspend_wallet(db: &mongodb::Database, owner_id: &str) -> AppResult<()> {
    db.collection::<BillingWallet>(BILLING_WALLET)
        .update_one(
            doc! { "owner_id": owner_id },
            doc! {
                "$set": {
                    "suspended": true,
                    "collection_state": "suspended",
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }
            },
        )
        .await?;
    Ok(())
}

pub(super) fn is_entitled(ctx: &BillingRouteContext, entitlements: &[Entitlement]) -> bool {
    route_entitled(
        [
            &ctx.service_slug,
            &ctx.catalog_service_id,
            &ctx.user_service_id,
        ],
        entitlements,
    )
}

pub(crate) fn route_entitled(ids: [&Option<String>; 3], entitlements: &[Entitlement]) -> bool {
    entitlements.iter().any(|e| {
        matches!(e.code.as_str(), "*" | "all_services")
            || ids
                .into_iter()
                .flatten()
                .any(|s| !s.trim().is_empty() && s == &e.code)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use chrono::Utc;
    use mongodb::bson::doc;
    use serde_json::json;
    use uuid::Uuid;

    use crate::models::billing_rate_cache::BillingRateCache;
    use crate::models::billing_wallet::{BillingWallet, CollectionState, PlanKind};
    use crate::models::service_billing::{BillingMetric, ServiceBilling};
    use crate::models::usage_meter::CredentialClass;
    use crate::services::billing::lago_client::{
        Entitlement, LagoAck, LagoError, LagoEvent, LagoUsage, OwnerProvisionInput,
    };
    use crate::services::billing::route_context::{BillingRouteContext, NodeIntent};
    use crate::services::billing::route_inventory::BillingIngress;
    use crate::test_utils::connect_test_database;

    use super::{LagoApi, gate_and_reserve, try_reserve_prepaid};

    #[derive(Clone)]
    struct EntitledLago {
        entitlements: Vec<Entitlement>,
    }

    #[async_trait]
    impl LagoApi for EntitledLago {
        async fn tax_config(
            &self,
            _: &str,
            _: &str,
        ) -> crate::errors::AppResult<crate::services::billing::lago_client::LagoTaxConfig>
        {
            Ok(crate::services::billing::taxes::zero_config())
        }
        async fn ensure_customer(
            &self,
            owner: &OwnerProvisionInput,
        ) -> crate::errors::AppResult<String> {
            Ok(owner.external_customer_id.clone())
        }

        async fn ensure_subscription(
            &self,
            customer_id: &str,
            _plan_code: &str,
        ) -> crate::errors::AppResult<String> {
            Ok(customer_id.to_string())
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
        ) -> crate::errors::AppResult<LagoUsage> {
            crate::services::billing::lago_client::require_subscription_id(subscription_id)?;
            Ok(LagoUsage {
                customer_id: customer_id.to_string(),
                subscription_id: subscription_id.to_string(),
                raw: json!({}),
            })
        }

        async fn wallet_balance(&self, _customer_id: &str) -> crate::errors::AppResult<i64> {
            Ok(0)
        }

        async fn entitlements(
            &self,
            _subscription_id: &str,
        ) -> crate::errors::AppResult<Vec<Entitlement>> {
            Ok(self.entitlements.clone())
        }
    }

    fn wallet(owner_id: &str, balance_credits: i64) -> BillingWallet {
        let now = Utc::now();
        BillingWallet {
            snapshot_generation: 0,
            tax_generation: 0,
            stripe_enrollment: None,
            tax_guard_token: None,
            id: Uuid::new_v4().to_string(),
            owner_id: owner_id.to_string(),
            lago_customer_id: owner_id.to_string(),
            lago_wallet_id: Some(format!("{owner_id}:wallet")),
            lago_subscription_id: Some(format!("{owner_id}:plan")),
            plan_kind: PlanKind::Prepaid,
            balance_credits: crate::models::credits::Credits::from_whole(balance_credits),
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
            created_at: now,
            updated_at: now,
        }
    }

    async fn insert_platform_rate(db: &mongodb::Database, credits: i64) {
        db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .insert_one(BillingRateCache {
                id: BillingRateCache::cache_id("platform_requests", None),
                lago_metric_code: "platform_requests".to_string(),
                model: None,
                credits_per_unit_micros: credits * 1_000_000,
                credits_per_unit_pico: None,
                synced_at: Utc::now(),
                retired_at: None,
            })
            .await
            .expect("insert platform rate");
    }

    fn route_context(owner_id: &str) -> BillingRouteContext {
        BillingRouteContext::new(
            BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner_id.to_string(),
            "actor-1".to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            None::<&ServiceBilling>,
            false,
        )
        .with_platform_metering(true)
    }

    #[tokio::test]
    async fn batch_prices_preserve_model_precedence_fallback_and_failure() {
        use crate::models::service_billing::ResaleSpec;
        use crate::services::billing::route_context::PublicBillingAdmission;
        let db = connect_test_database("component_prices").await.unwrap();
        let mut ctx = route_context("owner");
        ctx.platform_components.push(ResaleSpec {
            metric: BillingMetric::OutputTokens,
            lago_metric_code: "output".into(),
        });
        ctx.public_admission = Some(PublicBillingAdmission {
            call_id: "call".into(),
            model_id: "model".into(),
            expires_at: Utc::now() + chrono::Duration::minutes(1),
        });
        insert_platform_rate(&db, 3).await;
        let mut selected = crate::billing_integration_tests::rate("platform_requests", Utc::now());
        selected.model = Some("model".into());
        selected.id = BillingRateCache::cache_id("platform_requests", selected.model.as_deref());
        let rates = db.collection::<BillingRateCache>(super::BILLING_RATE_CACHE);
        rates.insert_one(&selected).await.unwrap();
        let estimate = || super::estimate_layer_reservations(&db, &ctx, 900);
        assert!(
            matches!(estimate().await, Err(crate::errors::AppError::BillingNotConfigured(message)) if message.contains("output"))
        );
        rates
            .insert_one(crate::billing_integration_tests::rate("output", Utc::now()))
            .await
            .unwrap();
        let layers = estimate().await.unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(
            layers[0].credits_per_unit_micros,
            selected.credits_per_unit_micros
        );
        assert_eq!(layers[1].lago_metric_code, "output");
        for field in ["synced_at", "retired_at"] {
            let mut invalid = selected.clone();
            if field == "synced_at" {
                invalid.synced_at -= chrono::Duration::hours(1);
            } else {
                invalid.retired_at = Some(Utc::now());
            }
            rates
                .replace_one(doc! {"_id":&selected.id}, invalid)
                .await
                .unwrap();
            assert!(matches!(
                estimate().await,
                Err(crate::errors::AppError::BillingNotConfigured(_))
            ));
        }
        db.drop().await.unwrap();
    }

    async fn machine_pending_fixture(
        label: &str,
    ) -> (mongodb::Database, crate::models::usage_meter::UsageMeterRow) {
        use crate::models::credits::Credits;
        use crate::models::usage_meter::{BillingLayer, COLLECTION_NAME as USAGE_METER};

        let db = crate::test_utils::connect_transaction_test_database(label).await;
        let owner_id = Uuid::new_v4().to_string();
        let mut wallet = wallet(&owner_id, 10);
        wallet.reserved_credits = Credits::from_whole(1);
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(&wallet)
            .await
            .expect("insert reserved wallet");
        let mut row = super::super::meter::reserved_row(
            &route_context(&owner_id),
            BillingLayer::Platform,
            BillingMetric::MachineRunningSeconds,
            "remote_machine_running_seconds_v1".into(),
            None,
            None,
        );
        row.wallet_id = Some(wallet.id);
        row.reserved_credits = Credits::from_whole(1);
        row.updated_at = Utc::now() - chrono::Duration::hours(1);
        db.collection::<crate::models::usage_meter::UsageMeterRow>(USAGE_METER)
            .insert_one(&row)
            .await
            .expect("insert pending Machine liability");
        (db, row)
    }

    #[tokio::test]
    async fn machine_pending_hold_survives_generic_timeout_and_release() {
        use crate::models::credits::Credits;
        use crate::models::usage_meter::{
            COLLECTION_NAME as USAGE_METER, UsageMeterRow, UsageStatus,
        };

        let (db, row) = machine_pending_fixture("machine_pending_release").await;
        assert_eq!(
            super::abandon_stale_unforwarded(&db, Utc::now())
                .await
                .expect("generic abandonment"),
            0
        );
        assert_eq!(
            super::release_unforwarded_rows(
                &db,
                &row.billing_request_id,
                UsageStatus::Failed,
                Some("generic caller failure"),
            )
            .await
            .expect("generic explicit release"),
            0
        );
        assert!(
            !super::release_one_unforwarded_row(&db, &row, UsageStatus::Abandoned, None)
                .await
                .expect("stale-row release helper")
        );
        let saved = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .find_one(doc! { "_id": &row.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, UsageStatus::Reserved);
        assert!(!saved.released);
        assert!(saved.quantity.is_none());
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": &row.billing_owner_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wallet.reserved_credits, Credits::from_whole(1));
        assert_eq!(wallet.pending_lago_debits, Credits::ZERO);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn machine_settlement_cannot_exceed_reserved_wallet_funds() {
        use crate::models::credits::Credits;
        use crate::models::usage_meter::{COLLECTION_NAME as USAGE_METER, UsageStatus};

        let (db, mut row) = machine_pending_fixture("machine_settlement_bound").await;
        row.status = UsageStatus::Finalized;
        row.quantity = Some(2);
        db.collection::<crate::models::usage_meter::UsageMeterRow>(USAGE_METER)
            .replace_one(doc! { "_id": &row.id }, &row)
            .await
            .unwrap();
        let error = super::apply_settlement_for_row(&db, &row, Credits::from_whole(2))
            .await
            .expect_err("Machine settlement must never create unfunded wallet liability");
        assert!(matches!(error, crate::errors::AppError::Internal(_)));
        let wallet = db
            .collection::<mongodb::bson::Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": &row.billing_owner_id })
            .await
            .unwrap()
            .unwrap();
        assert!(!wallet.contains_key("active_settlement"));
        let wallet: BillingWallet = mongodb::bson::from_document(wallet).unwrap();
        assert_eq!(wallet.reserved_credits, Credits::from_whole(1));
        assert_eq!(wallet.pending_lago_debits, Credits::ZERO);
        assert_eq!(wallet.balance_credits, Credits::from_whole(10));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn machine_guards_preserve_service_timeout_release() {
        use crate::models::credits::Credits;
        use crate::models::usage_meter::{
            COLLECTION_NAME as USAGE_METER, UsageMeterRow, UsageStatus,
        };

        let (db, mut row) = machine_pending_fixture("machine_service_release").await;
        row.metric = BillingMetric::Requests;
        db.collection::<UsageMeterRow>(USAGE_METER)
            .replace_one(doc! { "_id": &row.id }, &row)
            .await
            .unwrap();
        assert_eq!(
            super::abandon_stale_unforwarded(&db, Utc::now())
                .await
                .expect("ordinary service hold remains reclaimable"),
            1
        );
        let saved = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .find_one(doc! { "_id": &row.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, UsageStatus::Abandoned);
        assert!(saved.released);
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": &row.billing_owner_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wallet.reserved_credits, Credits::ZERO);
        assert_eq!(wallet.pending_lago_debits, Credits::ZERO);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_prepaid_reserves_never_overcommit_wallet() {
        let Some(db) = connect_test_database("billing_reserve_concurrency").await else {
            return;
        };
        let owner_id = "owner-concurrent";
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(wallet(owner_id, 10))
            .await
            .expect("insert wallet");

        let db = Arc::new(db);
        let mut tasks = Vec::new();
        for _ in 0..20 {
            let db = db.clone();
            tasks.push(tokio::spawn(async move {
                try_reserve_prepaid(
                    &db,
                    owner_id,
                    crate::models::credits::Credits::from_whole(1),
                )
                .await
                .expect("reserve query")
                .is_some()
            }));
        }

        let mut successes = 0;
        for task in tasks {
            if task.await.expect("reserve task") {
                successes += 1;
            }
        }
        let saved = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");

        assert_eq!(successes, 10);
        assert_eq!(
            saved.reserved_credits,
            crate::models::credits::Credits::from_whole(10)
        );
        assert_eq!(
            saved.available_credits().unwrap(),
            crate::models::credits::Credits::from_whole(0)
        );
    }

    #[tokio::test]
    async fn gate_fails_closed_when_entitlement_is_missing() {
        let Some(db) = connect_test_database("billing_gate_entitlement").await else {
            return;
        };
        let owner_id = "owner-no-entitlement";
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(wallet(owner_id, 10))
            .await
            .expect("insert wallet");
        insert_platform_rate(&db, 1).await;
        let lago = EntitledLago {
            entitlements: Vec::new(),
        };

        let err = gate_and_reserve(&db, Some(&lago), &route_context(owner_id), false, 900)
            .await
            .expect_err("missing entitlement must deny");

        assert!(matches!(
            err,
            crate::errors::AppError::PlanEntitlementRequired(_)
        ));
    }

    #[tokio::test]
    async fn missing_wallet_degrades_to_meter_only() {
        let Some(db) = connect_test_database("billing_gate_missing_wallet").await else {
            return;
        };
        let owner_id = "owner-missing-wallet";
        let reservation = gate_and_reserve(&db, None, &route_context(owner_id), false, 900)
            .await
            .expect("missing wallet should not deny proxy traffic");

        assert!(reservation.is_none());
    }

    #[tokio::test]
    async fn gate_reserves_against_cached_rate_when_entitled() {
        let Some(db) = connect_test_database("billing_gate_reserves").await else {
            return;
        };
        let owner_id = "owner-entitled";
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(wallet(owner_id, 10))
            .await
            .expect("insert wallet");
        insert_platform_rate(&db, 3).await;
        let lago = EntitledLago {
            entitlements: vec![Entitlement {
                code: "service-one".to_string(),
                raw: json!({}),
            }],
        };

        let reservation = gate_and_reserve(&db, Some(&lago), &route_context(owner_id), false, 900)
            .await
            .expect("gate")
            .expect("reservation");
        let saved = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");

        assert_eq!(
            reservation.total_reserved_credits,
            crate::models::credits::Credits::from_whole(3)
        );
        assert_eq!(
            saved.reserved_credits,
            crate::models::credits::Credits::from_whole(3)
        );
        assert_eq!(
            saved.available_credits().unwrap(),
            crate::models::credits::Credits::from_whole(7)
        );
    }

    #[tokio::test]
    async fn gate_fails_closed_when_rate_is_retired() {
        let Some(db) = connect_test_database("billing_gate_retired_rate").await else {
            return;
        };
        let owner_id = "owner-retired-rate";
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(wallet(owner_id, 10))
            .await
            .expect("insert wallet");
        insert_platform_rate(&db, 3).await;
        let lago = EntitledLago {
            entitlements: vec![Entitlement {
                code: "service-one".to_string(),
                raw: json!({}),
            }],
        };
        let live = gate_and_reserve(&db, Some(&lago), &route_context(owner_id), false, 900)
            .await
            .expect("live rate gate")
            .expect("live rate reservation");
        assert_eq!(
            live.total_reserved_credits,
            crate::models::credits::Credits::from_whole(3)
        );

        db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .update_one(
                doc! { "_id": BillingRateCache::cache_id("platform_requests", None) },
                doc! { "$set": { "retired_at": mongodb::bson::DateTime::from_chrono(Utc::now()) } },
            )
            .await
            .expect("retire rate");
        let err = gate_and_reserve(&db, Some(&lago), &route_context(owner_id), false, 900)
            .await
            .expect_err("a retired rate must deny new reservations");
        let saved = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");

        assert!(matches!(
            err,
            crate::errors::AppError::BillingNotConfigured(ref message)
                if message == "billing rate is retired for metric platform_requests"
        ));
        // Only the live-rate reservation holds credits; the refusal reserved none.
        assert_eq!(
            saved.reserved_credits,
            crate::models::credits::Credits::from_whole(3)
        );
    }
}

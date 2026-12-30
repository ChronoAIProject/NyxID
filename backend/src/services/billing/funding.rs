use super::recovery_batch::{self, Failures};
use crate::models::credits::Credits;
use crate::mw::request_trace::model::Billing as BillingPhase;
use std::cmp::Ordering;

use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, Bson, Document, doc};
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::billing_ledger::BillingLedgerEventType;
use crate::models::credit_grant::{
    COLLECTION_NAME as CREDIT_GRANTS, CreditGrant, CreditGrantSettlementLock,
};
use crate::models::usage_allowance_period::{
    AllowanceSettlementLock, COLLECTION_NAME as USAGE_ALLOWANCE_PERIODS, UsageAllowancePeriod,
};
use crate::models::usage_meter::{
    AllowanceConsumptionAllocation, AllowanceReservationAllocation, BillingLayer,
    COLLECTION_NAME as USAGE_METER, GrantConsumptionAllocation, GrantReservationAllocation,
    UsageFunding, UsageMeterRow,
};

use super::reservation::LayerReservation;
use super::route_context::BillingRouteContext;
use crate::mw::request_trace::{Phase, PhaseTimer};

// Older meter rows used the user connection ID as service_id when no catalog
// identity was supplied. It is not a canonical catalog ID; retain slug matching
// for those callers without allowing a different canonical ID to reuse a slug.
fn catalog_service_id(row: &UsageMeterRow) -> Option<&str> {
    row.service_id
        .as_deref()
        .filter(|id| Some(*id) != row.user_service_id.as_deref())
}

const FUNDING_CLAIM_LEASE_SECS: i64 = 60;
const BENEFIT_ADMISSION_BUSY: &str = "Issued or included credit settlement is completing; retry";
const WALLET_ADMISSION_BUSY: &str = "Purchased credit settlement is completing; retry";

mod machine;
pub use machine::{
    RuntimeFundingCandidates, prepare_sandbox_window_funding, reserve_runtime_window_in_session,
};

/// Pool admission has a cancellation deadline. Commit every funding hold and
/// its recoverable meter row together, including allowance and grant funding.
pub(super) async fn reserve_and_open_pool(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    wallet: &crate::models::billing_wallet::BillingWallet,
    layers: Vec<LayerReservation>,
) -> AppResult<super::reservation::BillingReservation> {
    reserve_and_open_durable(db, ctx, wallet, layers).await
}

pub(super) async fn reserve_and_open_public(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    wallet: &crate::models::billing_wallet::BillingWallet,
    layers: Vec<LayerReservation>,
) -> AppResult<super::reservation::BillingReservation> {
    if ctx.public_admission.is_none() || ctx.pool_attempt.is_some() {
        return Err(AppError::BillingProviderUnavailable(
            "Invalid public billing admission".into(),
        ));
    }
    reserve_and_open_durable(db, ctx, wallet, layers).await
}

pub(super) async fn reserve_and_open_managed(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    wallet: &crate::models::billing_wallet::BillingWallet,
    layers: Vec<LayerReservation>,
) -> AppResult<super::reservation::BillingReservation> {
    if ctx.managed_admission.is_none()
        || ctx.public_admission.is_some()
        || ctx.pool_attempt.is_some()
    {
        return Err(AppError::BillingNotConfigured(
            "Invalid managed admission".into(),
        ));
    }
    reserve_and_open_durable(db, ctx, wallet, layers).await
}

pub(super) async fn reserve_and_open_ordinary(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    wallet: &crate::models::billing_wallet::BillingWallet,
    layers: Vec<LayerReservation>,
) -> AppResult<super::reservation::BillingReservation> {
    reserve_and_open_durable(db, ctx, wallet, layers).await
}

fn reserve_and_open_durable<'a>(
    db: &'a mongodb::Database,
    ctx: &'a BillingRouteContext,
    wallet: &'a crate::models::billing_wallet::BillingWallet,
    layers: Vec<LayerReservation>,
) -> futures::future::BoxFuture<'a, AppResult<super::reservation::BillingReservation>> {
    Box::pin(async move {
        let _turn = BillingPhase::WalletWait
            .measure(super::contention::wallet_turn(db, &wallet.id))
            .await;
        let mut budget = super::contention::Budget::new();
        loop {
            let result = recovery_batch::annotate_waits(reserve_and_open_durable_once(
                db,
                ctx,
                wallet,
                layers.clone(),
            ))
            .await;
            let mut helped = false;
            match &result {
                Err(AppError::Conflict(reason)) if reason == WALLET_ADMISSION_BUSY => {
                    // Help only this wallet, outside the admission transaction.
                    // Re-read its counters on retry; never reserve against an
                    // unapplied actual debit or reject ordinary concurrent use
                    // merely because its journal is still completing.
                    if let Err(error) = recovery_batch::annotate_waits(
                        super::reservation::finish_wallet_settlement(
                            db,
                            &wallet.id,
                            &ctx.billing_owner_id,
                        ),
                    )
                    .await
                    {
                        if !super::contention::retryable(&error) {
                            return Err(error);
                        }
                        tracing::debug!("Wallet admission helper is waiting for settlement");
                    } else {
                        helped = true;
                    }
                }
                Err(AppError::Conflict(reason)) if reason == BENEFIT_ADMISSION_BUSY => {
                    // The next attempt reloads and helps relevant usable
                    // candidates before acquiring a fresh transaction snapshot.
                }
                Err(error)
                    if !matches!(error, AppError::Conflict(_))
                        && super::contention::retryable(error) => {}
                _ => return result,
            }
            let _backoff = BillingPhase::Retry.start();
            if !(if helped {
                budget.retry_immediately()
            } else {
                budget.retry().await
            }) {
                break;
            }
        }
        Err(AppError::Conflict(
            "Billing settlement is busy; retry".into(),
        ))
    })
}

fn reserve_and_open_durable_once<'a>(
    db: &'a mongodb::Database,
    ctx: &'a BillingRouteContext,
    wallet: &'a crate::models::billing_wallet::BillingWallet,
    layers: Vec<LayerReservation>,
) -> futures::future::BoxFuture<'a, AppResult<super::reservation::BillingReservation>> {
    Box::pin(async move {
        let preparation = BillingPhase::FundingPrepare.start();
        let service_id = ctx.catalog_service_id.as_deref().map(str::to_owned);
        let now = Utc::now();
        // Discover candidates before creating any periods or helping a settlement.
        // Reservation still checks live availability in the transaction below.
        let eligible = |layer: &LayerReservation| {
            layer.layer == BillingLayer::Platform
                && (ctx.model_tariff.is_none()
                    || super::amounts::rate_pico(
                        layer.credits_per_unit_pico,
                        layer.credits_per_unit_micros,
                    ) != 0)
        };
        let metrics: Vec<_> = layers
            .iter()
            .filter(|layer| eligible(layer))
            .map(|layer| layer.metric)
            .collect();
        let (definitions, mut grants) = tokio::try_join!(
            super::allowances::applicable_for_metrics(
                db,
                &ctx.billing_owner_id,
                service_id.as_deref(),
                ctx.service_slug.as_deref(),
                &metrics,
            ),
            super::grants::list_active_for_user(db, &ctx.billing_owner_id, now),
        )?;
        // Keep a slot for every layer, including free and resale layers with
        // the same metric as an eligible platform component.
        let mut allowance_candidates = Vec::with_capacity(layers.len());
        for layer in &layers {
            let mut periods = Vec::new();
            for definition in definitions
                .iter()
                .filter(|row| eligible(layer) && row.metric == layer.metric)
            {
                periods.push(
                    super::allowances::ensure_current_period(
                        db,
                        definition,
                        &ctx.billing_owner_id,
                        now,
                    )
                    .await?,
                );
            }
            periods.sort_by(|a, b| expiry_order(a.period_end, b.period_end));
            allowance_candidates.push(periods);
        }
        grants.retain(|grant| {
            super::grants::service_scope_applies(
                &grant.scope,
                service_id.as_deref(),
                ctx.service_slug.as_deref(),
            )
        });
        grants.sort_by(|a, b| {
            expiry_order(a.expires_at, b.expires_at).then_with(|| a.created_at.cmp(&b.created_at))
        });
        for periods in &allowance_candidates {
            for period in periods {
                if super::allowances::available_period_quantity(period) > 0
                    && let Some(lock) = &period.active_settlement
                {
                    complete_allowance_lock(db, &period.id, &period.allowance_id, lock)
                        .await
                        .map_err(super::contention::helper_error)?;
                }
            }
        }
        for grant in &grants {
            if super::service_limits::available_for_service(
                grant,
                service_id.as_deref(),
                ctx.service_slug.as_deref(),
            )? > Credits::ZERO
                && let Some(lock) = &grant.active_settlement
            {
                complete_grant_lock(db, &grant.id, lock)
                    .await
                    .map_err(super::contention::helper_error)?;
            }
        }
        let mut session = db.client().start_session().await?;
        let db = db.clone();
        let ctx = ctx.clone();
        let wallet_id = wallet.id.clone();
        let expected_subscription = wallet.lago_subscription_id.clone();
        let duplicate_reservation = super::reservation::BillingReservation {
            owner_id: ctx.billing_owner_id.clone(),
            wallet_id: wallet.id.clone(),
            total_reserved_credits: Credits::ZERO,
            layers: vec![],
        };
        let winner_ctx = ctx.clone();
        let failure_db = db.clone();
        let owner_id = ctx.billing_owner_id.clone();
        let mut transaction_attempt = 0;
        drop(preparation);
        let transaction_timer = PhaseTimer::start(Phase::FundingTransaction);
        let result = session.start_transaction().and_run2(async move |session| {
        let retry = if transaction_attempt > 0 { BillingPhase::Retry.start() } else { None };
        super::contention::transaction_retry(&mut transaction_attempt).await;
        drop(retry);
        let result: AppResult<super::reservation::BillingReservation> = async {
            let now = Utc::now();
            if let Some(work)=&ctx.workspace {
                if work.owner()!=ctx.billing_owner_id || work.owner()!=ctx.actor_user_id {return Err(AppError::AssistantTurnRequired)}
                work.check_snapshot(&db,session).await?;
            }
            if let Some(tariff)=&ctx.model_tariff {super::model_tariffs::fence_admission(&db,session,tariff).await?;}
            if let Some(admission) = &ctx.public_admission {
                use crate::models::platform_public_budget::{CALLS,PublicCallReservation};
                if admission.expires_at <= now { return Err(AppError::BillingProviderUnavailable("Public admission expired".into())); }
                let gross=layers.iter().map(|layer| layer.reserved_credits).try_fold(Credits::ZERO,Credits::checked_add)?;
                let digest=crate::services::platform_public_budget_service::route_digest(&ctx)?;
                if ctx.public_probe {
                    crate::services::platform_public_contract_service::fund_probe_in_session(&db, session, &ctx, &layers).await?;
                } else if db.collection::<PublicCallReservation>(CALLS).update_one(doc! {
                    "_id":&admission.call_id,"state":"prepared","billing_request_id":&ctx.billing_request_id,
                    "sponsor_owner_user_id":&ctx.billing_owner_id,"credential_api_key_id":&ctx.api_key_id,
                    "route_digest":digest,"model_id":&admission.model_id,
                    "expires_at":{"$gt":bson::DateTime::from_chrono(now)},"maximum":{"$gte":gross.decimal()},
                },doc! {"$set":{"state":"funded"}}).session(&mut *session).await?.matched_count != 1 {
                    return Err(AppError::Conflict("Public funding authority changed".into()));
                }
            } else if let Some(admission) = &ctx.managed_admission {
                use crate::models::managed_execution::{COLLECTION_NAME,ManagedExecution};
                let gross=layers.iter().map(|layer| layer.reserved_credits).try_fold(Credits::ZERO,Credits::checked_add)?;
                if admission.expires_at <= now || db.collection::<ManagedExecution>(COLLECTION_NAME).update_one(doc! {
                    "_id":&admission.execution_id,"state":"prepared","billing_request_id":&ctx.billing_request_id,
                    "billing_owner_id":&ctx.billing_owner_id,"actor_user_id":&ctx.actor_user_id,
                    "route_digest":&admission.route_digest,"expires_at":{"$gt":bson::DateTime::from_chrono(now)},
                },doc! {"$set":{"state":"funded","maximum":gross.decimal(),"updated_at":bson::DateTime::from_chrono(now)}})
                    .session(&mut *session).await?.matched_count != 1 {
                    return Err(AppError::Conflict("Managed funding authority changed".into()));
                }
            } else if ctx.pool_attempt.as_ref().is_some_and(|attempt| attempt.lease_until <= now) {
                return Err(AppError::BillingProviderUnavailable("Pool admission expired".into()));
            }
            let wallets = db.collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME);
            let row = wallets.find_one(doc! { "_id": &wallet_id, "owner_id": &ctx.billing_owner_id })
                .session(&mut *session).await?
                .ok_or_else(|| AppError::BillingNotConfigured("Wallet no longer exists".into()))?;
            // The lock is outside the public wallet model. Check the same
            // transaction snapshot, and only block positive wallet holds.
            let settling = !matches!(row.get("active_settlement"), None | Some(Bson::Null));
            let wallet: crate::models::billing_wallet::BillingWallet = bson::from_document(row)
                .map_err(|_| AppError::Internal("Invalid billing wallet".into()))?;
            if let Some(cleanup)=&ctx.cleanup {
                cleanup.claim(&db,session,&ctx).await?;
            } else if wallet.is_suspended() { return Err(AppError::WalletSuspended); }
            if ctx.workspace.is_some() && wallet.lago_subscription_id.as_deref().is_none_or(str::is_empty) {
                return Err(AppError::BillingNotConfigured("Organization subscription is missing".into()));
            }
            if wallet.lago_subscription_id != expected_subscription { return Err(AppError::Conflict("Billing subscription changed; retry".into())); }
            let mut layers = layers.clone();
            let mut tax_profile = None;
            for (layer, candidates) in layers.iter_mut().zip(&allowance_candidates) {
                let mut remaining = layer.estimated_quantity.max(0);
                for candidate in candidates {
                    if remaining == 0 { break; }
                    let periods = db.collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS);
                    let Some(period) = periods.find_one(doc! { "_id": &candidate.id })
                        .session(&mut *session).await? else { continue; };
                    if super::allowances::available_period_quantity(&period) <= 0 { continue; }
                    if period.active_settlement.is_some() {
                        return Err(AppError::Conflict(BENEFIT_ADMISSION_BUSY.into()));
                    }
                    if period.period_end.is_some_and(|end| end <= now) { continue; }
                    let wanted = remaining.min(super::allowances::available_period_quantity(&period));
                    if wanted <= 0 { continue; }
                    let changed = periods.update_one(doc! { "_id": &period.id }, doc! {
                        "$inc": { "reserved_quantity": wanted },
                        "$set": { "updated_at": bson::DateTime::from_chrono(now) },
                    }).session(&mut *session).await?;
                    if changed.modified_count != 1 {
                        return Err(AppError::Conflict("Allowance changed during admission".into()));
                    }
                    layer.allowance_reservations.push(AllowanceReservationAllocation {
                        allowance_id: period.allowance_id, period_id: period.id, quantity: wanted,
                    });
                    remaining -= wanted;
                }
                let rate = super::amounts::rate_pico(layer.credits_per_unit_pico, layer.credits_per_unit_micros);
                let mut remaining_cost = super::amounts::cost(rate, remaining)?;
                for candidate in &grants {
                    if remaining_cost == Credits::ZERO { break; }
                    let collection = db.collection::<CreditGrant>(CREDIT_GRANTS);
                    let Some(grant) = collection.find_one(doc! { "_id": &candidate.id })
                        .session(&mut *session).await? else { continue; };
                    if super::service_limits::available_for_service(&grant, service_id.as_deref(), ctx.service_slug.as_deref())? <= Credits::ZERO { continue; }
                    if grant.active_settlement.is_some() {
                        return Err(AppError::Conflict(BENEFIT_ADMISSION_BUSY.into()));
                    }
                    if grant.revoke_requested_at.is_some() { continue; }
                    let wanted = remaining_cost.min(super::service_limits::available_for_service(&grant, service_id.as_deref(), ctx.service_slug.as_deref())?);
                    if wanted <= Credits::ZERO { continue; }
                    let (filter, update, key) = super::service_limits::reservation_change(&grant, service_id.as_deref(), ctx.service_slug.as_deref(), wanted, now)?;
                    let changed = collection.update_one(filter, update).session(&mut *session).await?;
                    if changed.modified_count == 0 { continue; }
                    layer.grant_reservations.push(GrantReservationAllocation { grant_id: grant.id, amount: wanted, service_limit_key: key });
                    remaining_cost = remaining_cost.checked_sub(wanted)?;
                }
                // The submitted job already exists. Meter its bounded cleanup
                // at the normal rate and settle the actual usage with no new hold.
                let gross = super::taxes::reserve_gross_in_session(
                    &db, session, &wallet, layer, remaining_cost,ctx.cleanup.is_some(), &mut tax_profile,
                ).await?;
                #[cfg(test)]
                crate::billing_integration_tests::hold_release::point(
                    crate::billing_integration_tests::hold_release::Phase::LayerTaxRead,
                ).await;
                layer.reserved_credits = if ctx.cleanup.is_some() { Credits::ZERO } else { gross };
            }
            let total = layers.iter().map(|layer| layer.reserved_credits)
                .try_fold(Credits::ZERO, Credits::checked_add)?;
            if total > Credits::ZERO {
                if settling {
                    return Err(AppError::Conflict(WALLET_ADMISSION_BUSY.into()));
                }
                let prepaid = wallet.plan_kind == crate::models::billing_wallet::PlanKind::Prepaid;
                let available = if ctx.model_tariff.is_none() && !prepaid && wallet.has_payment_instrument {
                    wallet.available_with_overdraft_credits()?
                } else { wallet.available_credits()? };
                if !prepaid && wallet.available_with_overdraft_credits()? <= Credits::ZERO {
                    return Err(AppError::WalletSuspended);
                }
                if available < total {
                    return Err(if ctx.model_tariff.is_none() && !prepaid && wallet.has_payment_instrument {
                        AppError::WalletSuspended
                    } else { AppError::InsufficientCredits });
                }
                let reserved = wallet.reserved_credits.checked_add(total)?;
                let changed = wallets.update_one(doc! { "_id": &wallet.id }, doc! {
                    "$set": { "reserved_credits": reserved, "updated_at": bson::DateTime::from_chrono(now) },
                }).session(&mut *session).await?;
                if changed.modified_count != 1 {
                    return Err(AppError::Conflict("Wallet changed during admission".into()));
                }
            }
            let reservation = super::reservation::BillingReservation {
                owner_id: ctx.billing_owner_id.clone(), wallet_id: wallet.id,
                total_reserved_credits: total, layers,
            };
            let mut rows = Vec::new();
            if ctx.platform_metered() {
                for (metric, code) in ctx.platform_specs() {
                    rows.push(super::meter::reserved_row(&ctx, BillingLayer::Platform, metric,
                        code.to_owned(), Some(&reservation), None));
                }
            }
            if let Some(resale) = &ctx.resale {
                rows.push(super::meter::reserved_row(&ctx, BillingLayer::Resale, resale.metric,
                    resale.lago_metric_code.clone(), Some(&reservation), None));
            }
            if let Some(admission)=&ctx.public_admission {
                use crate::models::platform_public_budget::CALLS;
                let ids:Vec<_>=rows.iter().map(|row|row.id.clone()).collect();
                if ids.is_empty() { return Err(AppError::BillingProviderUnavailable("Public meter is missing".into())); }
                let collection = if ctx.public_probe { crate::models::platform_public_contract::PROBES } else { CALLS };
                if db.collection::<Document>(collection).update_one(doc! {"_id":&admission.call_id,"state":"funded"},
                    doc! {"$set":{"meter_row_ids":ids}}).session(&mut *session).await?.matched_count != 1 {
                    return Err(AppError::Conflict("Public meter authority changed".into()));
                }
            }
            if let Some(admission)=&ctx.managed_admission {
                use crate::models::managed_execution::{COLLECTION_NAME,ManagedExecution};
                let ids:Vec<_>=rows.iter().map(|row|row.id.clone()).collect();
                if ids.is_empty() { return Err(AppError::BillingNotConfigured("Managed meter is missing".into())); }
                if db.collection::<ManagedExecution>(COLLECTION_NAME).update_one(doc! {"_id":&admission.execution_id,"state":"funded"},
                    doc! {"$set":{"meter_row_ids":ids}}).session(&mut *session).await?.matched_count != 1 {
                    return Err(AppError::Conflict("Managed funding authority changed".into()));
                }
            }
            if let Some(guest) = &ctx.org_channel_guest {
                crate::services::org_channel_service::budget::reserve(&db, session, guest, &rows, &reservation.layers).await?;
            }
            if !rows.is_empty() {
                if let Some(admission)=&ctx.managed_admission {
                    let mut documents = Vec::with_capacity(rows.len());
                    for mut row in rows {
                        if let Some(funding) = row.funding.as_mut() {
                            funding.settlement_rate = Some(Credits::from_pico(super::amounts::rate_pico(
                                funding.credits_per_unit_pico, funding.credits_per_unit_micros))?);
                        }
                        let mut document = bson::to_document(&row).map_err(|_| AppError::Internal("Managed meter encoding failed".into()))?;
                        document.insert("managed_execution_id", &admission.execution_id);
                        documents.push(document);
                    }
                    db.collection::<Document>(USAGE_METER).insert_many(documents).session(&mut *session).await?;
                } else if let Some(admission) = &ctx.public_admission {
                    let documents = rows.iter().map(|row| {
                        let mut document = bson::to_document(row).map_err(|_| AppError::Internal("Public meter encoding failed".into()))?;
                        document.insert("public_call_id", &admission.call_id);
                        Ok(document)
                    }).collect::<AppResult<Vec<_>>>()?;
                    db.collection::<Document>(USAGE_METER).insert_many(documents).session(&mut *session).await?;
                } else {
                    db.collection::<UsageMeterRow>(USAGE_METER).insert_many(rows).session(&mut *session).await?;
                }
            }
            Ok(reservation)
        }.await;
        crate::services::api_key_mutation_service::transaction_result(result)
    }).await.map_err(crate::services::api_key_mutation_service::map_transaction_error);
        transaction_timer.finish();
        if result.is_err()
            && BillingPhase::Meter
                .measure(super::meter::has_complete_funded_meter(
                    &failure_db,
                    &winner_ctx,
                ))
                .await?
        {
            // The winning duplicate owns all holds. Never compensate or suspend it.
            return Ok(duplicate_reservation);
        }
        if matches!(result, Err(AppError::WalletSuspended)) {
            super::reservation::suspend_wallet(&failure_db, &owner_id).await?;
        }
        result
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FundingSettlement {
    pub wallet_charge_credits: Credits,
    pub lago_billable_quantity_micros: i64,
}

pub async fn release_usage_reservations(
    db: &mongodb::Database,
    row: &UsageMeterRow,
) -> AppResult<()> {
    if machine::is_runtime_allocation(row) {
        return Err(AppError::BillingProviderUnavailable(
            "Machine liability requires evidence-backed settlement, including zero usage".into(),
        ));
    }
    if row.org_channel_guest.is_some() {
        crate::services::org_channel_service::budget::settle(db, &row.id, Credits::ZERO).await?;
    }
    let Some(funding) = row.funding.as_ref() else {
        return Ok(());
    };
    for reservation in &funding.allowance_reservations {
        let operation_id = format!("{}:allowance-release:{}", row.id, reservation.period_id);
        if has_allowance_operation(row, &operation_id) {
            finish_allowance_operation_if_locked(db, &reservation.period_id, &operation_id).await?;
        } else {
            settle_allowance_resource(
                db,
                row,
                &reservation.allowance_id,
                &reservation.period_id,
                &operation_id,
                reservation.quantity.max(0),
                0,
                true,
            )
            .await?;
        }
    }
    for reservation in &funding.grant_reservations {
        let operation_id = format!("{}:grant-release:{}", row.id, reservation.grant_id);
        if has_grant_operation(row, &operation_id) {
            finish_grant_operation_if_locked(db, &reservation.grant_id, &operation_id).await?;
        } else {
            settle_grant_resource(
                db,
                row,
                &reservation.grant_id,
                &operation_id,
                reservation.amount.max(Credits::ZERO),
                Credits::ZERO,
                reservation.service_limit_key.as_deref(),
                true,
            )
            .await?;
        }
    }
    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! { "_id": &row.id, "funding.settled": { "$ne": true } },
            doc! {
                "$set": {
                    "funding.settled": true,
                    "funding.wallet_charge_credits": 0_i64,
                    "funding.lago_billable_quantity_micros": 0_i64,
                    "funding.settled_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$unset": {
                    "funding.settlement_claim_id": "",
                    "funding.settlement_claimed_at": "",
                },
            },
        )
        .await?;
    Ok(())
}

pub async fn recover_terminal_releases(db: &mongodb::Database) -> AppResult<u64> {
    let mut failures = Failures::default();
    let mut recovered = recover_resource_settlement_locks(db, &mut failures).await?;
    let rows: Vec<bson::Document> = db
        .collection::<bson::Document>(USAGE_METER)
        .find(super::recovery_indexes::terminal_filter())
        .sort(doc! {"updated_at":1})
        .limit(recovery_batch::limit(500))
        .await?
        .try_collect()
        .await?;
    for raw in rows {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        if failures
            .unit(async {
                let row = recovery_batch::decode(&raw)?;
                release_usage_reservations(db, &row).await
            })
            .await
            .is_some()
        {
            recovered += 1;
        }
    }
    failures.finish(recovered)
}

/// Complete resource operations left between their durable lock and lock
/// clear. Any worker may help these operations: every mutation and usage-row
/// allocation is guarded by the operation id, and grant ledger appends are
/// deduplicated. This also recovers locks on rows that exhausted the normal
/// settlement retry budget before a later request needs the same benefit.
async fn finish_usage_resource_locks(db: &mongodb::Database, usage_id: &str) -> AppResult<()> {
    let mut periods = db
        .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
        .find(doc! { "active_settlement.usage_row_id": usage_id })
        .await?;
    while let Some(period) = periods.try_next().await? {
        if let Some(lock) = period.active_settlement {
            complete_allowance_lock(db, &period.id, &period.allowance_id, &lock).await?;
        }
    }
    let mut grants = db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .find(doc! { "active_settlement.usage_row_id": usage_id })
        .await?;
    while let Some(grant) = grants.try_next().await? {
        if let Some(lock) = grant.active_settlement {
            complete_grant_lock(db, &grant.id, &lock).await?;
        }
    }
    Ok(())
}

/// Conditional WRITE is essential: a snapshot read alone allows takeover and
/// wallet settlement to commit concurrently on a different resource. The nonce
/// guarantees a write conflict with takeover/finalization in either order.
async fn fence_resource_operation(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    usage_id: &str,
    expected_claim: Option<&str>,
    release: bool,
) -> mongodb::error::Result<()> {
    let mut filter =
        doc! { "_id": usage_id, "funding.settled": { "$ne": true }, "released": release };
    if release {
        filter.insert("status", doc! { "$in": ["failed", "abandoned"] });
    } else {
        let claim = expected_claim
            .ok_or_else(|| mongodb::error::Error::custom("Usage settlement claim missing"))?;
        filter.insert("funding.settlement_claim_id", claim);
    }
    let result = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            filter,
            doc! { "$set": { "funding.resource_operation_fence": Uuid::new_v4().to_string() } },
        )
        .session(session)
        .await?;
    if result.modified_count != 1 {
        return Err(mongodb::error::Error::custom(
            "Usage settlement ownership changed",
        ));
    }
    Ok(())
}
async fn recover_resource_settlement_locks(
    db: &mongodb::Database,
    failures: &mut Failures,
) -> AppResult<u64> {
    let allowance_periods: Vec<bson::Document> = db
        .collection::<bson::Document>(USAGE_ALLOWANCE_PERIODS)
        .find(doc! { "active_settlement": { "$type": "object" } })
        .sort(doc! {"active_settlement.updated_at":1})
        .limit(recovery_batch::limit(500))
        .await?
        .try_collect()
        .await?;
    let grants: Vec<bson::Document> = db
        .collection::<bson::Document>(CREDIT_GRANTS)
        .find(doc! { "active_settlement": { "$type": "object" } })
        .sort(doc! {"active_settlement.updated_at":1})
        .limit(recovery_batch::limit(500))
        .await?
        .try_collect()
        .await?;

    let mut recovered = 0;
    for raw in allowance_periods {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        if let Some(n) = failures
            .unit(async {
                let period: UsageAllowancePeriod = recovery_batch::decode(&raw)?;
                if let Some(lock) = period.active_settlement {
                    complete_allowance_lock(db, &period.id, &period.allowance_id, &lock).await?;
                    return Ok(1);
                }
                Ok(0)
            })
            .await
        {
            recovered += n;
        }
    }
    for raw in grants {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        if let Some(n) = failures
            .unit(async {
                let grant: CreditGrant = recovery_batch::decode(&raw)?;
                if let Some(lock) = grant.active_settlement {
                    complete_grant_lock(db, &grant.id, &lock).await?;
                    return Ok(1);
                }
                Ok(0)
            })
            .await
        {
            recovered += n;
        }
    }
    Ok(recovered)
}

pub(super) fn spendable_grant_filter(
    grant_id: &str,
    amount: Credits,
    now: DateTime<Utc>,
) -> Document {
    doc! {
        "_id": grant_id,
        "status": "active",
        "$and": [
            { "$or": [
                { "expires_at": Bson::Null },
                { "expires_at": { "$exists": false } },
                { "expires_at": { "$gt": bson::DateTime::from_chrono(now) } },
            ] },
            { "$expr": {
                "$gte": [
                    { "$subtract": ["$remaining", "$reserved"] },
                    amount,
                ]
            } },
        ],
    }
}

fn expiry_order(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Convert a finalized usage row's funding reservations into actual
/// consumption. Each allowance/grant document has a single bounded settlement
/// lock. The resource mutation is applied first, then the operation id is
/// persisted on the usage row before the lock is cleared. A retry can therefore
/// finish either side of a crash without consuming the same benefit twice.
pub fn settle_usage_funding<'a>(
    db: &'a mongodb::Database,
    row: &'a UsageMeterRow,
) -> futures::future::BoxFuture<'a, AppResult<FundingSettlement>> {
    Box::pin(async move {
        machine::validate_runtime_settlement(row)?;
        if let Some(funding) = row.funding.as_ref()
            && funding.settled
        {
            return Ok(settlement_from_funding(funding));
        }
        if row.wallet_id.is_none() {
            return Ok(FundingSettlement {
                wallet_charge_credits: Credits::ZERO,
                lago_billable_quantity_micros: 0,
            });
        }
        // Legacy rows retain wallet-only semantics across retries.
        if row.funding.is_none() {
            // An explicit zero final quantity returns the saved hold without
            // pricing consumption. Missing rates still block nonzero usage.
            if row.reserved_credits > Credits::ZERO
                && row.quantity != Some(0)
                && super::reservation::find_rate(db, &row.lago_metric_code, row.model.as_deref())
                    .await?
                    .is_none()
            {
                return Err(super::recovery_batch::waiting(
                    AppError::BillingNotConfigured(
                        "legacy settlement rate unavailable; retaining its hold for recovery"
                            .into(),
                    ),
                ));
            }
            let funding = bson::to_bson(&UsageFunding {
                wallet_only: true,
                ..UsageFunding::default()
            })
            .map_err(|e| AppError::Internal(e.to_string()))?;
            db.collection::<UsageMeterRow>(USAGE_METER)
                .update_one(
                    doc! { "_id": &row.id, "funding": Bson::Null },
                    doc! {
                        "$set": {
                            "funding": funding,
                            "reserved_credits": row.reserved_credits,
                        },
                    },
                )
                .await?;
        }

        let claim_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let stale_before = now - Duration::seconds(FUNDING_CLAIM_LEASE_SECS);
        let claimed = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find_one_and_update(
            doc! {
                "_id": &row.id,
                "released": false,
                "funding.settled": { "$ne": true },
                "$or": [
                    { "funding.settlement_claim_id": Bson::Null },
                    { "funding.settlement_claim_id": { "$exists": false } },
                    { "funding.settlement_claimed_at": { "$lte": bson::DateTime::from_chrono(stale_before) } },
                ],
            },
            doc! { "$set": {
                "funding.settlement_claim_id": &claim_id,
                "funding.settlement_claimed_at": bson::DateTime::from_chrono(now),
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await?;
        let Some(mut claimed) = claimed else {
            let current = db
                .collection::<UsageMeterRow>(USAGE_METER)
                .find_one(doc! { "_id": &row.id })
                .await?
                .ok_or_else(|| AppError::Internal("usage funding row disappeared".to_string()))?;
            if let Some(funding) = current.funding.as_ref()
                && funding.settled
            {
                return Ok(settlement_from_funding(funding));
            }
            return Err(super::recovery_batch::waiting(AppError::Internal(format!(
                "usage funding settlement is busy for row {}",
                row.id
            ))));
        };

        finish_usage_resource_locks(db, &claimed.id).await?;
        refresh_claimed_funding(db, &mut claimed, &claim_id).await?;
        machine::validate_runtime_settlement(&claimed)?;
        let reserved_only = machine::is_runtime_allocation(&claimed);

        let quantity = claimed.quantity.unwrap_or(0).max(0);
        let rate = if let Some(rate) = claimed.funding.as_ref().and_then(|f| f.settlement_rate) {
            rate.pico()
        } else {
            let rate = settlement_rate_pico(db, &claimed).await?;
            let frozen = db
                .collection::<UsageMeterRow>(USAGE_METER)
                .update_one(
                    doc! { "_id": &claimed.id, "funding.settlement_claim_id": &claim_id },
                    doc! { "$set": { "funding.settlement_rate": Credits::from_pico(rate)? } },
                )
                .await?;
            if frozen.matched_count != 1 {
                return Err(AppError::Internal(
                    "funding rate freeze lost its settlement claim".into(),
                ));
            }
            rate
        };
        let mut allowance_covered = claimed
            .funding
            .as_ref()
            .map(|value| {
                value
                    .allowance_consumptions
                    .iter()
                    .map(|allocation| allocation.quantity.max(0))
                    .sum::<i64>()
            })
            .unwrap_or(0)
            .min(quantity);

        let allowance_reservations = claimed
            .funding
            .as_ref()
            .map(|value| value.allowance_reservations.clone())
            .unwrap_or_default();
        for reservation in allowance_reservations {
            let operation_id = format!("{}:allowance:{}", claimed.id, reservation.period_id);
            if has_allowance_operation(&claimed, &operation_id) {
                finish_allowance_operation_if_locked(db, &reservation.period_id, &operation_id)
                    .await?;
                continue;
            }
            let consume = reservation
                .quantity
                .max(0)
                .min(quantity.saturating_sub(allowance_covered));
            if settle_allowance_resource(
                db,
                &claimed,
                &reservation.allowance_id,
                &reservation.period_id,
                &operation_id,
                reservation.quantity.max(0),
                consume,
                true,
            )
            .await?
            {
                refresh_claimed_funding(db, &mut claimed, &claim_id).await?;
                allowance_covered = allowance_consumed(&claimed)?.min(quantity);
            } else if reserved_only {
                return Err(AppError::BillingProviderUnavailable(
                    "Reserved Machine allowance requires reconciliation".into(),
                ));
            }
        }

        let wallet_only = claimed.funding.as_ref().is_some_and(|f| f.wallet_only);
        if !reserved_only
            && !wallet_only
            && claimed.layer == BillingLayer::Platform
            && allowance_covered < quantity
        {
            let definitions = super::allowances::applicable_allowances(
                db,
                &claimed.billing_owner_id,
                catalog_service_id(&claimed),
                claimed.service_slug.as_deref(),
                claimed.metric,
            )
            .await?;
            let now = Utc::now();
            let mut periods = Vec::new();
            for definition in definitions {
                let period = super::allowances::ensure_current_period(
                    db,
                    &definition,
                    &claimed.billing_owner_id,
                    now,
                )
                .await?;
                periods.push((definition.id, period));
            }
            periods
                .sort_by(|(_, left), (_, right)| expiry_order(left.period_end, right.period_end));
            for (allowance_id, period) in periods {
                if allowance_covered >= quantity {
                    break;
                }
                let operation_id = format!("{}:allowance-extra:{}", claimed.id, period.id);
                if has_allowance_operation(&claimed, &operation_id) {
                    finish_allowance_operation_if_locked(db, &period.id, &operation_id).await?;
                    continue;
                }
                let consume = super::allowances::available_period_quantity(&period)
                    .min(quantity.saturating_sub(allowance_covered));
                if consume <= 0 {
                    continue;
                }
                #[cfg(test)]
                allocation_tests::pause_allowance_extra(&period.id).await;
                if settle_allowance_resource(
                    db,
                    &claimed,
                    &allowance_id,
                    &period.id,
                    &operation_id,
                    0,
                    consume,
                    false,
                )
                .await?
                {
                    refresh_claimed_funding(db, &mut claimed, &claim_id).await?;
                    allowance_covered = allowance_consumed(&claimed)?.min(quantity);
                }
            }
        }

        let total = super::amounts::cost(rate, quantity)?;
        let allowance = super::amounts::cost(rate, allowance_covered)?;
        let charge_after_allowance = total.checked_sub(allowance)?;
        let mut grant_covered = claimed
            .funding
            .as_ref()
            .map(|value| {
                value
                    .grant_consumptions
                    .iter()
                    .map(|allocation| allocation.amount.max(Credits::ZERO))
                    .try_fold(Credits::ZERO, Credits::checked_add)
            })
            .transpose()?
            .unwrap_or(Credits::ZERO)
            .min(charge_after_allowance);
        let grant_reservations = claimed
            .funding
            .as_ref()
            .map(|value| value.grant_reservations.clone())
            .unwrap_or_default();
        for reservation in grant_reservations {
            let operation_id = format!("{}:grant:{}", claimed.id, reservation.grant_id);
            if has_grant_operation(&claimed, &operation_id) {
                finish_grant_operation_if_locked(db, &reservation.grant_id, &operation_id).await?;
                continue;
            }
            let consume = reservation
                .amount
                .max(Credits::ZERO)
                .min(charge_after_allowance.checked_sub(grant_covered)?);
            if settle_grant_resource(
                db,
                &claimed,
                &reservation.grant_id,
                &operation_id,
                reservation.amount.max(Credits::ZERO),
                consume,
                reservation.service_limit_key.as_deref(),
                true,
            )
            .await?
            {
                refresh_claimed_funding(db, &mut claimed, &claim_id).await?;
                grant_covered = Credits::checked_sum(
                    claimed
                        .funding
                        .as_ref()
                        .into_iter()
                        .flat_map(|f| f.grant_consumptions.iter().map(|a| a.amount)),
                )?
                .min(charge_after_allowance);
            } else if reserved_only {
                return Err(AppError::BillingProviderUnavailable(
                    "Reserved Machine grant requires reconciliation".into(),
                ));
            }
        }

        if !reserved_only && !wallet_only && grant_covered < charge_after_allowance {
            let now = Utc::now();
            let mut grants =
                super::grants::list_active_for_user(db, &claimed.billing_owner_id, now).await?;
            grants.retain(|grant| {
                super::grants::service_scope_applies(
                    &grant.scope,
                    catalog_service_id(&claimed),
                    claimed.service_slug.as_deref(),
                )
            });
            grants.sort_by(|left, right| {
                expiry_order(left.expires_at, right.expires_at)
                    .then_with(|| left.created_at.cmp(&right.created_at))
            });
            for grant in grants {
                if grant_covered >= charge_after_allowance {
                    break;
                }
                let operation_id = format!("{}:grant-extra:{}", claimed.id, grant.id);
                if has_grant_operation(&claimed, &operation_id) {
                    finish_grant_operation_if_locked(db, &grant.id, &operation_id).await?;
                    continue;
                }
                let consume = super::service_limits::available_for_service(
                    &grant,
                    catalog_service_id(&claimed),
                    claimed.service_slug.as_deref(),
                )?
                .min(charge_after_allowance.checked_sub(grant_covered)?);
                if consume <= Credits::ZERO {
                    continue;
                }
                if settle_grant_resource(
                    db,
                    &claimed,
                    &grant.id,
                    &operation_id,
                    Credits::ZERO,
                    consume,
                    super::service_limits::rule_key(
                        &grant,
                        catalog_service_id(&claimed),
                        claimed.service_slug.as_deref(),
                    )
                    .as_deref(),
                    false,
                )
                .await?
                {
                    refresh_claimed_funding(db, &mut claimed, &claim_id).await?;
                    grant_covered = Credits::checked_sum(
                        claimed
                            .funding
                            .as_ref()
                            .into_iter()
                            .flat_map(|f| f.grant_consumptions.iter().map(|a| a.amount)),
                    )?
                    .min(charge_after_allowance);
                }
            }
        }

        let wallet = charge_after_allowance.checked_sub(grant_covered)?;
        let applied_tax = super::taxes::settlement_tax(db, &claimed, wallet).await?;
        let tax = applied_tax
            .as_ref()
            .map(|snapshot| super::taxes::tax_half_up(wallet, snapshot.rate_percent))
            .transpose()?
            .unwrap_or(Credits::ZERO);
        let wallet_charge_credits = wallet.checked_add(tax)?;
        if reserved_only && wallet_charge_credits > claimed.reserved_credits {
            return Err(AppError::BillingProviderUnavailable(
                "Machine settlement exceeds its funded wallet window".into(),
            ));
        }
        // Grant- and allowance-funded usage is deliberately absent from Lago's
        // charging stream. Only the wallet-funded fraction is emitted, so Lago's
        // invoice, NyxID's pending debit, wallet refresh, and drift comparison all
        // describe the same chargeable usage.
        let settled_at = bson::DateTime::from_chrono(Utc::now());
        let fields = doc! {
            "funding.settled": true,
            "funding.total_charge": total,
            "funding.allowance_funded_quantity": allowance_covered,
            "funding.allowance_funded": allowance,
            "funding.grant_funded": grant_covered,
            "funding.wallet_funded": wallet,
            "funding.wallet_charge_credits": wallet_charge_credits,
            "funding.wallet_tax_credits": tax,
            "funding.applied_tax": bson::to_bson(&applied_tax).map_err(|e| AppError::Internal(e.to_string()))?,
            "funding.settled_at": settled_at,
            "updated_at": settled_at,
        };
        if claimed.org_channel_guest.is_some() {
            crate::services::org_channel_service::budget::settle(
                db,
                &claimed.id,
                total.checked_add(tax)?,
            )
            .await?;
        }
        super::lago_carry::commit_settlement(
            db,
            &claimed,
            wallet,
            Credits::from_pico(rate)?,
            fields,
        )
        .await
    })
}

pub(super) fn settlement_from_funding(funding: &UsageFunding) -> FundingSettlement {
    FundingSettlement {
        wallet_charge_credits: funding
            .wallet_charge_credits
            .unwrap_or(Credits::ZERO)
            .max(Credits::ZERO),
        lago_billable_quantity_micros: funding.lago_billable_quantity_micros.unwrap_or(0).max(0),
    }
}

async fn settlement_rate_pico(db: &mongodb::Database, row: &UsageMeterRow) -> AppResult<i128> {
    if let Some(rate) =
        super::reservation::find_rate(db, &row.lago_metric_code, row.model.as_deref()).await?
    {
        return Ok(super::amounts::rate_pico(
            rate.credits_per_unit_pico,
            rate.credits_per_unit_micros,
        ));
    }
    if row.model.is_some()
        && let Some(rate) = super::reservation::find_rate(db, &row.lago_metric_code, None).await?
    {
        return Ok(super::amounts::rate_pico(
            rate.credits_per_unit_pico,
            rate.credits_per_unit_micros,
        ));
    }
    Ok(row
        .funding
        .as_ref()
        .map(|value| {
            super::amounts::rate_pico(value.credits_per_unit_pico, value.credits_per_unit_micros)
        })
        .unwrap_or(0)
        .max(0))
}

async fn refresh_claimed_funding(
    db: &mongodb::Database,
    row: &mut UsageMeterRow,
    expected_claim: &str,
) -> AppResult<()> {
    *row = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find_one(doc! { "_id": &row.id, "funding.settlement_claim_id": expected_claim, "funding.settled": { "$ne": true }, "released": false })
        .await?
        .ok_or_else(|| AppError::Internal("usage funding row disappeared".to_string()))?;
    Ok(())
}

fn allowance_consumed(row: &UsageMeterRow) -> AppResult<i64> {
    row.funding
        .as_ref()
        .into_iter()
        .flat_map(|f| f.allowance_consumptions.iter())
        .try_fold(0_i64, |total, allocation| {
            total
                .checked_add(allocation.quantity)
                .ok_or_else(|| AppError::Internal("Allowance consumption overflow".into()))
        })
}

fn has_allowance_operation(row: &UsageMeterRow, operation_id: &str) -> bool {
    row.funding.as_ref().is_some_and(|funding| {
        funding
            .allowance_consumptions
            .iter()
            .any(|allocation| allocation.operation_id == operation_id)
    })
}

fn has_grant_operation(row: &UsageMeterRow, operation_id: &str) -> bool {
    row.funding.as_ref().is_some_and(|funding| {
        funding
            .grant_consumptions
            .iter()
            .any(|allocation| allocation.operation_id == operation_id)
    })
}

async fn finish_allowance_operation_if_locked(
    db: &mongodb::Database,
    period_id: &str,
    operation_id: &str,
) -> AppResult<()> {
    let Some(period) = db
        .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
        .find_one(doc! {
            "_id": period_id,
            "active_settlement.operation_id": operation_id,
        })
        .await?
    else {
        return Ok(());
    };
    if let Some(lock) = period.active_settlement {
        complete_allowance_lock(db, period_id, &period.allowance_id, &lock).await?;
    }
    Ok(())
}

async fn finish_grant_operation_if_locked(
    db: &mongodb::Database,
    grant_id: &str,
    operation_id: &str,
) -> AppResult<()> {
    let Some(grant) = db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .find_one(doc! {
            "_id": grant_id,
            "active_settlement.operation_id": operation_id,
        })
        .await?
    else {
        return Ok(());
    };
    if let Some(lock) = grant.active_settlement {
        complete_grant_lock(db, grant_id, &lock).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn settle_allowance_resource(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    allowance_id: &str,
    period_id: &str,
    operation_id: &str,
    reserved_quantity: i64,
    consume_quantity: i64,
    honor_reservation: bool,
) -> AppResult<bool> {
    let release = operation_id.contains(":allowance-release:");
    let expected_claim = row
        .funding
        .as_ref()
        .and_then(|f| f.settlement_claim_id.clone());
    let proposed_lock = AllowanceSettlementLock {
        operation_id: operation_id.to_string(),
        usage_row_id: row.id.clone(),
        reserved_quantity,
        consume_quantity,
        applied: false,
        updated_at: Utc::now(),
    };
    let mut budget = super::contention::Budget::new();
    for attempt in 0..16 {
        if attempt > 0 && !budget.retry().await {
            break;
        }
        let Some(mut period) = db
            .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
            .find_one(doc! { "_id": period_id })
            .await?
        else {
            return Ok(false);
        };
        if let Some(active) = period.active_settlement.as_ref() {
            if let Err(error) =
                complete_allowance_lock(db, period_id, &period.allowance_id, active).await
            {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                continue;
            }
            if active.operation_id == operation_id {
                return Ok(true);
            }
            // Helping a competing operation is progress, not a failed attempt
            // to acquire our own lock. Reload its counters and try immediately.
            let Some(current) = db
                .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
                .find_one(doc! {"_id": period_id})
                .await?
            else {
                return Ok(false);
            };
            period = current;
            if period.active_settlement.is_some() {
                continue;
            }
        }
        let mut lock = proposed_lock.clone();
        if !honor_reservation {
            if period.period_end.is_some_and(|end| end <= Utc::now()) {
                return Ok(false);
            }
            lock.consume_quantity = lock
                .consume_quantity
                .min(super::allowances::available_period_quantity(&period));
            if lock.consume_quantity <= 0 {
                return Ok(false);
            }
        }
        let consume_quantity = lock.consume_quantity;
        let mut filter = doc! {
            "_id": period_id,
            "$or": [
                { "active_settlement": Bson::Null },
                { "active_settlement": { "$exists": false } },
            ],
            "$expr": {
                "$and": [
                    { "$gte": ["$reserved_quantity", reserved_quantity] },
                    { "$gte": [
                        { "$add": [
                            { "$subtract": [
                                { "$subtract": ["$total_quantity", "$consumed_quantity"] },
                                "$reserved_quantity",
                            ] },
                            reserved_quantity,
                        ] },
                        consume_quantity,
                    ] },
                ]
            },
        };
        if !honor_reservation {
            filter.insert(
                "$and",
                vec![doc! { "$or": [
                    { "period_end": Bson::Null },
                    { "period_end": { "$exists": false } },
                    { "period_end": { "$gt": bson::DateTime::from_chrono(Utc::now()) } },
                ] }],
            );
        }
        let lock_bson = bson::to_bson(&lock).map_err(|error| {
            AppError::Internal(format!("failed to encode allowance lock: {error}"))
        })?;
        let tx_db = db.clone();
        let usage_id = row.id.clone();
        let op_id = operation_id.to_owned();
        let expected_claim = expected_claim.clone();
        let lock_update = doc! { "$set": { "active_settlement": lock_bson,
        "updated_at": bson::DateTime::from_chrono(Utc::now()) } };
        let mut session = db.client().start_session().await?;
        let mut transaction_attempt = 0;
        let (already_recorded, acquired) = session
            .start_transaction()
            .and_run2(async move |session| {
                super::contention::transaction_retry(&mut transaction_attempt).await;
                let current = tx_db
                    .collection::<UsageMeterRow>(USAGE_METER)
                    .find_one(doc! { "_id": &usage_id })
                    .session(&mut *session)
                    .await?;
                if current
                    .as_ref()
                    .is_some_and(|r| has_allowance_operation(r, &op_id))
                {
                    return Ok((true, false));
                }
                // No usage row means no durable owner for this operation.
                if current.is_none() {
                    return Err(mongodb::error::Error::custom(
                        "Usage funding owner disappeared",
                    ));
                }
                fence_resource_operation(
                    &tx_db,
                    session,
                    &usage_id,
                    expected_claim.as_deref(),
                    release,
                )
                .await?;
                let result = tx_db
                    .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
                    .update_one(filter.clone(), lock_update.clone())
                    .session(&mut *session)
                    .await?;
                Ok((false, result.modified_count == 1))
            })
            .await?;
        if already_recorded {
            if let Err(error) =
                finish_allowance_operation_if_locked(db, period_id, operation_id).await
            {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                continue;
            }
            return Ok(true);
        }
        if acquired {
            if let Err(error) = complete_allowance_lock(db, period_id, allowance_id, &lock).await {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                continue;
            }
            return Ok(true);
        }
        let Some(period) = db
            .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
            .find_one(doc! { "_id": period_id })
            .await?
        else {
            return Ok(false);
        };
        let Some(active) = period.active_settlement else {
            continue;
        };
        if let Err(error) =
            complete_allowance_lock(db, period_id, &period.allowance_id, &active).await
        {
            if !super::contention::retryable(&error) {
                return Err(error);
            }
            continue;
        }
        if active.operation_id == operation_id {
            return Ok(true);
        }
    }
    Err(super::recovery_batch::waiting(AppError::Internal(format!(
        "usage allowance settlement lock busy for period {period_id}"
    ))))
}

async fn complete_allowance_lock(
    db: &mongodb::Database,
    period_id: &str,
    allowance_id: &str,
    lock: &AllowanceSettlementLock,
) -> AppResult<()> {
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::AllowanceLocked,
    )
    .await;
    if !lock.applied {
        db.collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
            .update_one(
                doc! {
                    "_id": period_id,
                    "active_settlement.operation_id": &lock.operation_id,
                    "active_settlement.applied": false,
                },
                doc! {
                    "$inc": {
                        "reserved_quantity": -lock.reserved_quantity,
                        "consumed_quantity": lock.consume_quantity,
                    },
                    "$set": {
                        "active_settlement.applied": true,
                        "active_settlement.updated_at": bson::DateTime::from_chrono(Utc::now()),
                        "updated_at": bson::DateTime::from_chrono(Utc::now()),
                    },
                },
            )
            .await?;
    }
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::AllowanceApplied,
    )
    .await;
    let allocation = AllowanceConsumptionAllocation {
        operation_id: lock.operation_id.clone(),
        allowance_id: allowance_id.to_string(),
        period_id: period_id.to_string(),
        quantity: lock.consume_quantity,
    };
    let allocation_bson = bson::to_bson(&allocation).map_err(|error| {
        AppError::Internal(format!("failed to encode allowance consumption: {error}"))
    })?;
    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! {
                "_id": &lock.usage_row_id,
                "funding.allowance_consumptions.operation_id": { "$ne": &lock.operation_id },
            },
            doc! { "$push": { "funding.allowance_consumptions": allocation_bson } },
        )
        .await?;
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::AllowanceRecorded,
    )
    .await;
    db.collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
        .update_one(
            doc! {
                "_id": period_id,
                "active_settlement.operation_id": &lock.operation_id,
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

fn add_rule_filter(filter: &mut Document, index: usize, reserved: Credits, consume: Credits) {
    // Dot indexes in aggregation field paths do not index arrays; explicitly
    // take the frozen element before comparing exact integer counters.
    let rule = doc! { "$arrayElemAt": ["$service_limits", index as i64] };
    let expression = doc! { "$let": { "vars": { "rule": rule }, "in": { "$and": [
        { "$gte": ["$$rule.reserved", reserved] },
        { "$gte": [{ "$add": [{ "$subtract": ["$$rule.limit", { "$add": ["$$rule.consumed", "$$rule.reserved"] }] }, reserved] }, consume] },
    ] } } };
    filter
        .entry("$and".to_string())
        .or_insert_with(|| Bson::Array(Vec::new()));
    filter
        .get_array_mut("$and")
        .expect("and conditions")
        .push(doc! { "$expr": expression }.into());
}

#[allow(clippy::too_many_arguments)]
async fn settle_grant_resource(
    db: &mongodb::Database,
    row: &UsageMeterRow,
    grant_id: &str,
    operation_id: &str,
    reserved: Credits,
    consume: Credits,
    service_limit_key: Option<&str>,
    honor_reservation: bool,
) -> AppResult<bool> {
    let release = operation_id.contains(":grant-release:");
    let expected_claim = row
        .funding
        .as_ref()
        .and_then(|f| f.settlement_claim_id.clone());
    let proposed_lock = CreditGrantSettlementLock {
        operation_id: operation_id.to_string(),
        usage_row_id: row.id.clone(),
        reserved,
        consume,
        service_limit_key: service_limit_key.map(str::to_owned),
        applied: false,
        updated_at: Utc::now(),
    };
    let mut budget = super::contention::Budget::new();
    for attempt in 0..16 {
        if attempt > 0 && !budget.retry().await {
            break;
        }
        let Some(mut grant) = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": grant_id })
            .await?
        else {
            return Ok(false);
        };
        if let Some(active) = grant.active_settlement.as_ref() {
            if let Err(error) = complete_grant_lock(db, grant_id, active).await {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                continue;
            }
            if active.operation_id == operation_id {
                return Ok(true);
            }
            let Some(current) = db
                .collection::<CreditGrant>(CREDIT_GRANTS)
                .find_one(doc! {"_id": grant_id})
                .await?
            else {
                return Ok(false);
            };
            grant = current;
            if grant.active_settlement.is_some() {
                continue;
            }
        }
        if grant.status != crate::models::credit_grant::CreditGrantStatus::Active {
            return Ok(false);
        }
        let mut lock = proposed_lock.clone();
        if !honor_reservation {
            if grant.revoke_requested_at.is_some()
                || grant.issued_ledgered_at.is_none()
                || grant.expires_at.is_some_and(|end| end <= Utc::now())
            {
                return Ok(false);
            }
            lock.consume = lock
                .consume
                .min(super::service_limits::available_for_service(
                    &grant,
                    catalog_service_id(row),
                    row.service_slug.as_deref(),
                )?);
            if lock.consume <= Credits::ZERO {
                return Ok(false);
            }
        }
        let consume = lock.consume;
        let mut filter = doc! {
            "_id": grant_id,
            "status": "active",
            "$or": [
                { "active_settlement": Bson::Null },
                { "active_settlement": { "$exists": false } },
            ],
            "$expr": {
                "$and": [
                    { "$gte": ["$reserved", reserved] },
                    { "$gte": ["$remaining", consume] },
                    { "$gte": [
                        { "$add": [
                            { "$subtract": ["$remaining", "$reserved"] },
                            reserved,
                        ] },
                        consume,
                    ] },
                ]
            },
        };
        if !honor_reservation {
            filter.insert(
                "$and",
                vec![doc! { "$or": [
                    { "expires_at": Bson::Null },
                    { "expires_at": { "$exists": false } },
                    { "expires_at": { "$gt": bson::DateTime::from_chrono(Utc::now()) } },
                ] }],
            );
        }
        if !honor_reservation {
            filter.insert("revoke_requested_at", Bson::Null);
            filter.insert("issued_ledgered_at", doc! { "$type": "date" });
        }
        if let Some(key) = service_limit_key {
            let index = grant
                .service_limits
                .iter()
                .position(|r| r.key == key)
                .ok_or_else(|| AppError::Internal("Reserved service limit is missing".into()))?;
            add_rule_filter(&mut filter, index, reserved, consume);
        } else if super::service_limits::matching_rule(
            &grant,
            catalog_service_id(row),
            row.service_slug.as_deref(),
        )
        .is_some()
        {
            return Err(AppError::Internal(
                "Service limit identity missing from settlement".into(),
            ));
        }
        let lock_bson = bson::to_bson(&lock)
            .map_err(|error| AppError::Internal(format!("failed to encode grant lock: {error}")))?;
        let tx_db = db.clone();
        let usage_id = row.id.clone();
        let op_id = operation_id.to_owned();
        let expected_claim = expected_claim.clone();
        let lock_update = doc! { "$set": { "active_settlement": lock_bson,
        "updated_at": bson::DateTime::from_chrono(Utc::now()) } };
        let mut session = db.client().start_session().await?;
        let mut transaction_attempt = 0;
        let (already_recorded, acquired) = session
            .start_transaction()
            .and_run2(async move |session| {
                super::contention::transaction_retry(&mut transaction_attempt).await;
                let current = tx_db
                    .collection::<UsageMeterRow>(USAGE_METER)
                    .find_one(doc! { "_id": &usage_id })
                    .session(&mut *session)
                    .await?;
                if current
                    .as_ref()
                    .is_some_and(|r| has_grant_operation(r, &op_id))
                {
                    return Ok((true, false));
                }
                // No usage row means no durable owner for this operation.
                if current.is_none() {
                    return Err(mongodb::error::Error::custom(
                        "Usage funding owner disappeared",
                    ));
                }
                fence_resource_operation(
                    &tx_db,
                    session,
                    &usage_id,
                    expected_claim.as_deref(),
                    release,
                )
                .await?;
                let result = tx_db
                    .collection::<CreditGrant>(CREDIT_GRANTS)
                    .update_one(filter.clone(), lock_update.clone())
                    .session(&mut *session)
                    .await?;
                Ok((false, result.modified_count == 1))
            })
            .await?;
        if already_recorded {
            if let Err(error) = finish_grant_operation_if_locked(db, grant_id, operation_id).await {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                continue;
            }
            return Ok(true);
        }
        if acquired {
            if let Err(error) = complete_grant_lock(db, grant_id, &lock).await {
                if !super::contention::retryable(&error) {
                    return Err(error);
                }
                continue;
            }
            return Ok(true);
        }
        let Some(grant) = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": grant_id })
            .await?
        else {
            return Ok(false);
        };
        let Some(active) = grant.active_settlement else {
            continue;
        };
        if let Err(error) = complete_grant_lock(db, grant_id, &active).await {
            if !super::contention::retryable(&error) {
                return Err(error);
            }
            continue;
        }
        if active.operation_id == operation_id {
            return Ok(true);
        }
    }
    Err(super::recovery_batch::waiting(AppError::Internal(format!(
        "credit grant settlement lock busy for grant {grant_id}"
    ))))
}

async fn complete_grant_lock(
    db: &mongodb::Database,
    grant_id: &str,
    lock: &CreditGrantSettlementLock,
) -> AppResult<()> {
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::GrantLocked,
    )
    .await;
    if !lock.applied {
        let now = Utc::now();
        db.collection::<CreditGrant>(CREDIT_GRANTS)
            .update_one(
                doc! {
                    "_id": grant_id,
                    "active_settlement.operation_id": &lock.operation_id,
                    "active_settlement.applied": false,
                },
                vec![doc! { "$set": {
                    "reserved": { "$subtract": ["$reserved", lock.reserved] },
                    "remaining": { "$subtract": ["$remaining", lock.consume] },
                    "service_limits": { "$map": { "input": { "$ifNull": ["$service_limits", []] }, "as": "rule", "in": {
                        "$cond": [{ "$eq": ["$$rule.key", lock.service_limit_key.as_deref()] },
                            { "$mergeObjects": ["$$rule", {
                                "reserved": { "$subtract": ["$$rule.reserved", lock.reserved] },
                                "consumed": { "$add": ["$$rule.consumed", lock.consume] },
                            }] }, "$$rule"]
                    } } },
                    "status": { "$cond": [
                        { "$and": [{ "$eq": [{ "$ifNull": ["$revoke_requested_at", Bson::Null] }, Bson::Null] }, { "$lte": [ { "$subtract": ["$remaining", lock.consume] }, Credits::ZERO ] }] },
                        "consumed",
                        "$status",
                    ] },
                    "consumed_at": { "$cond": [
                        { "$lte": [
                            { "$subtract": ["$remaining", lock.consume] },
                            0_i64,
                        ] },
                        bson::DateTime::from_chrono(now),
                        "$consumed_at",
                    ] },
                    "active_settlement.applied": true,
                    "active_settlement.updated_at": bson::DateTime::from_chrono(now),
                    "updated_at": bson::DateTime::from_chrono(now),
                } }],
            )
            .await?;
    }
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::GrantApplied,
    )
    .await;
    let allocation = GrantConsumptionAllocation {
        operation_id: lock.operation_id.clone(),
        grant_id: grant_id.to_string(),
        amount: lock.consume,
        service_limit_key: lock.service_limit_key.clone(),
    };
    let allocation_bson = bson::to_bson(&allocation).map_err(|error| {
        AppError::Internal(format!("failed to encode grant consumption: {error}"))
    })?;
    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! {
                "_id": &lock.usage_row_id,
                "funding.grant_consumptions.operation_id": { "$ne": &lock.operation_id },
            },
            doc! { "$push": { "funding.grant_consumptions": allocation_bson } },
        )
        .await?;
    #[cfg(test)]
    crate::billing_integration_tests::hold_release::point(
        crate::billing_integration_tests::hold_release::Phase::GrantRecorded,
    )
    .await;
    if lock.consume > Credits::ZERO {
        if let (Some(grant), Some(usage_row)) = (
            db.collection::<CreditGrant>(CREDIT_GRANTS)
                .find_one(doc! { "_id": grant_id })
                .await?,
            db.collection::<UsageMeterRow>(USAGE_METER)
                .find_one(doc! { "_id": &lock.usage_row_id })
                .await?,
        ) {
            let ledgered = super::ledger::record_grant_event(
                db,
                BillingLedgerEventType::GrantConsumed,
                &grant.recipient_user_id,
                grant_id,
                lock.consume,
                Some(&usage_row),
                format!("grant-consumed:{}:{}", grant_id, lock.operation_id),
            )
            .await;
            if !ledgered {
                return Err(super::recovery_batch::waiting(AppError::Internal(format!(
                    "grant consumption ledger append is pending for operation {}",
                    lock.operation_id
                ))));
            }
        } else {
            return Err(AppError::Internal(format!(
                "grant consumption ledger context is missing for operation {}",
                lock.operation_id
            )));
        }
    }
    db.collection::<CreditGrant>(CREDIT_GRANTS)
        .update_one(
            doc! {
                "_id": grant_id,
                "active_settlement.operation_id": &lock.operation_id,
                "active_settlement.applied": true,
            },
            doc! {
                "$unset": { "active_settlement": "" },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
            },
        )
        .await?;
    super::grants::finalize_reclaim(db, grant_id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use crate::models::billing_ledger::{BillingLedgerEntry, COLLECTION_NAME as BILLING_LEDGER};
    use crate::models::billing_rate_cache::BillingRateCache;
    use crate::models::billing_target::{BillingServiceScope, BillingTargetKind};
    use crate::models::credit_grant::{
        COLLECTION_NAME as CREDIT_GRANTS, CreditGrantSettlementLock, CreditGrantStatus,
    };
    use crate::models::service_billing::BillingMetric;
    use crate::models::usage_allowance::{
        AllowanceRecurrence, COLLECTION_NAME as USAGE_ALLOWANCES, UsageAllowance,
    };
    use crate::models::usage_meter::{CredentialClass, UsageStatus};
    use crate::test_utils::connect_test_database;

    use super::*;

    pub(super) async fn ordinary(
        db: &mongodb::Database,
        owner: &str,
        service: Option<&str>,
        slug: Option<&str>,
        metric: crate::models::service_billing::BillingMetric,
        quantity: i64,
        rate: Credits,
    ) -> AppResult<super::super::reservation::BillingReservation> {
        use crate::models::billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS};
        let now = bson::DateTime::now();
        let mut wallet = match db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! { "owner_id": owner })
            .await?
        {
            Some(w) => w,
            None => {
                let w: BillingWallet = bson::from_document(doc! { "_id": Uuid::new_v4().to_string(), "owner_id": owner, "lago_customer_id": "customer", "plan_kind": "prepaid", "balance_credits": Credits::from_whole(1000000), "reserved_credits": Credits::ZERO, "collection_state": "good", "balance_synced_at": now, "created_at": now, "updated_at": now }).unwrap();
                db.collection::<BillingWallet>(WALLETS)
                    .insert_one(&w)
                    .await?;
                w
            }
        };
        super::super::taxes::seed_test_profiles(db).await;
        if wallet.lago_subscription_id.is_none() {
            wallet.lago_subscription_id = Some("test-subscription".into());
        }
        let ctx = BillingRouteContext::new(
            super::super::BillingIngress::Proxy,
            Uuid::new_v4().to_string(),
            owner.into(),
            owner.into(),
            None,
            None,
            service.map(str::to_owned),
            slug.map(str::to_owned),
            super::super::NodeIntent::Direct,
            "bearer".into(),
            crate::models::usage_meter::CredentialClass::UserOwned,
            metric,
            None,
            false,
        )
        .with_platform_metering(true);
        let layer = LayerReservation {
            country_tax_required: false,
            layer: BillingLayer::Platform,
            metric,
            lago_metric_code: ctx.platform_lago_metric_code.clone(),
            estimated_quantity: quantity,
            credits_per_unit_micros: 0,
            credits_per_unit_pico: Some(rate.pico().try_into().unwrap()),
            reserved_credits: rate.checked_mul(quantity)?,
            allowance_reservations: vec![],
            grant_reservations: vec![],
            tax_cache_ttl_secs: 900,
            applied_tax: None,
        };
        reserve_and_open_ordinary(db, &ctx, &wallet, vec![layer]).await
    }

    #[test]
    fn expiring_resources_sort_before_non_expiring_resources() {
        let early = Utc.with_ymd_and_hms(2026, 8, 22, 0, 0, 0).unwrap();
        let late = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
        assert_eq!(expiry_order(Some(early), Some(late)), Ordering::Less);
        assert_eq!(expiry_order(Some(early), None), Ordering::Less);
        assert_eq!(expiry_order(None, Some(late)), Ordering::Greater);
    }

    #[test]
    fn cost_multiplication_is_exact_beyond_legacy_micro_range() {
        assert_eq!(
            super::super::amounts::cost(super::super::amounts::rate_pico(None, 125_000), 8)
                .unwrap(),
            Credits::from_whole(1)
        );
        // The old assertion encoded lossy i64 micro saturation.
        assert_eq!(
            super::super::amounts::cost(super::super::amounts::rate_pico(None, i64::MAX), 2)
                .unwrap(),
            Credits::from_micros(i64::MAX).checked_mul(2).unwrap()
        );
    }

    #[tokio::test]
    async fn benefit_read_errors_leave_no_period_hold_or_meter() {
        for (collection, malformed) in [
            (
                USAGE_ALLOWANCES,
                doc! {
                    "is_active":true, "service_id":"catalog", "metric":"requests",
                    "target_kind":"all_users"
                },
            ),
            (
                CREDIT_GRANTS,
                doc! {
                    "recipient_user_id":"owner", "status":"active",
                    "issued_ledgered_at":bson::DateTime::now(), "remaining":1
                },
            ),
        ] {
            let db =
                crate::test_utils::connect_transaction_test_database("benefit_read_error").await;
            db.collection::<Document>(collection)
                .insert_one(malformed)
                .await
                .unwrap();
            let result = ordinary(
                &db,
                "owner",
                Some("catalog"),
                None,
                BillingMetric::Requests,
                1,
                Credits::from_whole(1),
            )
            .await;
            assert!(result.is_err(), "ignored malformed {collection} row");
            for name in [USAGE_ALLOWANCE_PERIODS, USAGE_METER] {
                assert_eq!(
                    db.collection::<Document>(name)
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    0
                );
            }
            let wallet = super::super::provisioning::get_wallet(&db, "owner")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(wallet.reserved_credits, Credits::ZERO);
            db.collection::<Document>(collection)
                .delete_many(doc! {})
                .await
                .unwrap();
            ordinary(
                &db,
                "owner",
                Some("catalog"),
                None,
                BillingMetric::Requests,
                1,
                Credits::from_whole(1),
            )
            .await
            .unwrap();
            db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn actual_usage_consumes_allowance_then_grant_then_wallet() {
        let Some(db) = connect_test_database("billing_funding_precedence").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let now = Utc::now();
        let owner_id = "funding-owner";
        let service_id = "funding-service";
        let service_slug = "funding-service";
        let allowance_id = "allowance-1";
        let window =
            super::super::allowances::allowance_window(AllowanceRecurrence::Daily, now, now);
        let period_id = super::super::allowances::period_id(allowance_id, owner_id, window.start);
        let grant_id = "grant-1";
        let row_id = "funding-row-1";

        db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .insert_one(BillingRateCache {
                id: BillingRateCache::cache_id("platform_funding", None),
                lago_metric_code: "platform_funding".to_string(),
                model: None,
                credits_per_unit_micros: 500_000,
                credits_per_unit_pico: None,
                synced_at: now,
                retired_at: None,
            })
            .await
            .expect("insert rate");
        db.collection::<UsageAllowance>(USAGE_ALLOWANCES)
            .insert_one(UsageAllowance {
                bundle_id: None,
                id: allowance_id.to_string(),
                service_id: service_id.to_string(),
                service_slug: service_slug.to_string(),
                metric: BillingMetric::Requests,
                quantity: 3,
                recurrence: AllowanceRecurrence::Daily,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                is_active: true,
                created_by: "admin-1".to_string(),
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert allowance");
        db.collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
            .insert_one(UsageAllowancePeriod {
                id: period_id.clone(),
                allowance_id: allowance_id.to_string(),
                owner_user_id: owner_id.to_string(),
                total_quantity: 3,
                consumed_quantity: 0,
                reserved_quantity: 1,
                period_start: window.start,
                period_end: window.end,
                active_settlement: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert allowance period");
        db.collection::<CreditGrant>(CREDIT_GRANTS)
            .insert_one(CreditGrant {
                service_limits: Vec::new(),
                revoke_requested_at: None,
                revoke_requested_by: None,
                id: grant_id.to_string(),
                batch_id: "batch-1".to_string(),
                schedule_origin: None,
                recipient_user_id: owner_id.to_string(),
                target_kind: BillingTargetKind::SelectedUsers,
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                amount_credits: 2,
                amount: crate::models::credits::Credits::from_micros(2_000_000),
                remaining: crate::models::credits::Credits::from_micros(2_000_000),
                reserved: crate::models::credits::Credits::from_micros(500_000),
                scope: BillingServiceScope {
                    all_services: true,
                    service_ids: Vec::new(),
                    service_slugs: Vec::new(),
                },
                expires_at: Some(now + Duration::days(1)),
                reason: None,
                granted_by: "admin-1".to_string(),
                status: CreditGrantStatus::Active,
                issued_ledgered_at: Some(now),
                terminal_ledgered_at: None,
                allow_org_transfer: false,
                transfer_origin: None,
                transferred_out: crate::models::credits::Credits::ZERO,
                terminal_amount: crate::models::credits::Credits::from_micros(0),
                active_settlement: None,
                created_at: now,
                updated_at: now,
                consumed_at: None,
                expired_at: None,
                revoked_at: None,
            })
            .await
            .expect("insert grant");

        let row = UsageMeterRow {
            model_tariff: None,
            org_channel_guest: None,
            workspace_execution: None,
            stuck_request_exit: None,
            rollup_pending: true,
            id: row_id.to_string(),
            transaction_id: "funding-tx-1".to_string(),
            billing_request_id: "funding-request-1".to_string(),
            layer: BillingLayer::Platform,
            flush_seq: None,
            billing_owner_id: owner_id.to_string(),
            wallet_id: Some("wallet-1".to_string()),
            actor_user_id: owner_id.to_string(),
            api_key_id: None,
            assistant_source: None,
            turn_usage: None,
            requested_model_label: None,
            user_service_id: None,
            service_id: Some(service_id.to_string()),
            service_slug: Some(service_slug.to_string()),
            metric: BillingMetric::Requests,
            lago_metric_code: "platform_funding".to_string(),
            operation: None,
            credential_class: CredentialClass::UserOwned,
            model: None,
            reported_model: None,
            token_breakdown: None,
            audio_tokens: None,
            image_tokens: None,
            reserved_credits: crate::models::credits::Credits::from_whole(0),
            funding: Some(UsageFunding {
                credits_per_unit_micros: 500_000,
                credits_per_unit_pico: None,
                allowance_reservations: vec![AllowanceReservationAllocation {
                    allowance_id: allowance_id.to_string(),
                    period_id: period_id.clone(),
                    quantity: 1,
                }],
                grant_reservations: vec![GrantReservationAllocation {
                    service_limit_key: None,
                    grant_id: grant_id.to_string(),
                    amount: crate::models::credits::Credits::from_micros(500_000),
                }],
                ..Default::default()
            }),
            quantity: Some(10),
            pending_resale_quantity: None,
            pending_platform_usage: None,
            usage_checkpoint: None,
            realtime_session: None,
            pool_attempt: None,
            machine_usage: None,
            status: UsageStatus::Finalized,
            forwarded: true,
            released: false,
            lago_acked: false,
            attempt: 0,
            settlement_attempts: 0,
            settlement_next_retry_at: None,
            created_at: now,
            updated_at: now,
            finalized_at: Some(now),
            expires_at: None,
            last_error: None,
        };
        db.collection::<UsageMeterRow>(USAGE_METER)
            .insert_one(&row)
            .await
            .expect("insert usage row");

        let settlement = settle_usage_funding(&db, &row)
            .await
            .expect("settle funding");
        // Issue #1672: preserve the exact 1.5-credit remainder instead of ceiling to 2.
        assert_eq!(settlement.wallet_charge_credits.to_string(), "1.5");
        assert_eq!(settlement.lago_billable_quantity_micros, 3_000_000);

        let period = db
            .collection::<UsageAllowancePeriod>(USAGE_ALLOWANCE_PERIODS)
            .find_one(doc! { "_id": &period_id })
            .await
            .expect("find period")
            .expect("period exists");
        assert_eq!(period.consumed_quantity, 3);
        assert_eq!(period.reserved_quantity, 0);
        let grant = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": grant_id })
            .await
            .expect("find grant")
            .expect("grant exists");
        assert_eq!(
            grant.remaining,
            crate::models::credits::Credits::from_micros(0)
        );
        assert_eq!(
            grant.reserved,
            crate::models::credits::Credits::from_micros(0)
        );
        assert_eq!(grant.status, CreditGrantStatus::Consumed);
        let saved = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .find_one(doc! { "_id": row_id })
            .await
            .expect("find usage row")
            .expect("usage row exists");
        let funding = saved.funding.expect("funding persisted");
        assert!(funding.settled);
        assert_eq!(funding.allowance_consumptions.len(), 2);
        assert_eq!(funding.grant_consumptions.len(), 2);

        // Recreate the crash point after the grant and usage allocation were
        // durable but before the ledger append/lock clear. Recovery must
        // restore the deduplicated journal entry and release the grant lock.
        let allocation = funding
            .grant_consumptions
            .last()
            .expect("grant allocation")
            .clone();
        let dedupe_key = format!(
            "grant-consumed:{}:{}",
            allocation.grant_id, allocation.operation_id
        );
        db.collection::<BillingLedgerEntry>(BILLING_LEDGER)
            .delete_one(doc! { "dedupe_key": &dedupe_key })
            .await
            .expect("delete tail ledger entry to simulate crash");
        // Checkpoints now commit atomically with the append. Recreate the
        // complete pre-append journal state; deleting only its tail would
        // simulate tampering, which authenticated checkpoints must reject.
        let previous: Vec<BillingLedgerEntry> = db
            .collection::<BillingLedgerEntry>(BILLING_LEDGER)
            .find(doc! {})
            .sort(doc! { "seq": 1 })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        for collection in [BILLING_LEDGER, "billing_account_balances"] {
            db.collection::<bson::Document>(collection)
                .delete_many(doc! {})
                .await
                .unwrap();
        }
        for entry in previous {
            super::super::ledger::append_chained_entry(
                &db,
                entry,
                &super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
            )
            .await
            .unwrap();
        }
        let lock = CreditGrantSettlementLock {
            service_limit_key: None,
            operation_id: allocation.operation_id.clone(),
            usage_row_id: row_id.to_string(),
            reserved: crate::models::credits::Credits::from_micros(0),
            consume: allocation.amount,
            applied: true,
            updated_at: now,
        };
        db.collection::<CreditGrant>(CREDIT_GRANTS)
            .update_one(
                doc! { "_id": grant_id },
                doc! { "$set": {
                    "active_settlement": bson::to_bson(&lock).expect("encode lock"),
                } },
            )
            .await
            .expect("restore grant settlement lock");

        let recovered = recover_terminal_releases(&db)
            .await
            .expect("recover grant consumption ledger");
        assert_eq!(recovered, 1);

        let recovered_grant = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": grant_id })
            .await
            .expect("find recovered grant")
            .expect("recovered grant exists");
        assert!(recovered_grant.active_settlement.is_none());
        assert_eq!(
            db.collection::<BillingLedgerEntry>(BILLING_LEDGER)
                .count_documents(doc! { "dedupe_key": dedupe_key })
                .await
                .expect("count recovered ledger entry"),
            1
        );
    }
}

#[cfg(test)]
mod target_tests;

#[cfg(test)]
mod pool_tests;

#[cfg(test)]
mod public_admission_tests {
    use super::*;
    use crate::models::platform_public_budget::{CALLS, PublicCallReservation, PublicCallState};
    use crate::services::billing::route_context::PublicBillingAdmission;
    #[tokio::test]
    async fn public_atomic_bridge_rolls_back_funding_and_call_transition_on_meter_failure() {
        let (db, mut ctx, wallet, layers) =
            super::pool_tests::fixture("public_atomic_funding").await;
        ctx.pool_attempt = None;
        ctx.api_key_id = Some("public-test-key".into());
        ctx.user_service_id = None;
        ctx.public_admission = Some(PublicBillingAdmission {
            call_id: Uuid::new_v4().to_string(),
            model_id: "pinned-model".into(),
            expires_at: Utc::now() + Duration::minutes(1),
        });
        let call = PublicCallReservation {
            continuation: false,
            id: ctx.public_admission.as_ref().unwrap().call_id.clone(),
            loop_id: Uuid::new_v4().to_string(),
            sponsor_owner_user_id: ctx.billing_owner_id.clone(),
            credential_api_key_id: ctx.api_key_id.clone().unwrap(),
            billing_request_id: ctx.billing_request_id.clone(),
            route_digest: crate::services::platform_public_budget_service::route_digest(&ctx)
                .unwrap(),
            model_id: "pinned-model".into(),
            state: PublicCallState::Prepared,
            maximum: Credits::from_pico(10).unwrap(),
            cap_charge: Credits::ZERO,
            meter_row_ids: vec![],
            next_reconcile_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(1),
        };
        db.collection::<PublicCallReservation>(CALLS)
            .insert_one(&call)
            .await
            .unwrap();
        let blocker = super::super::meter::reserved_row(
            &ctx,
            BillingLayer::Platform,
            crate::models::service_billing::BillingMetric::Tokens,
            "platform_tokens".into(),
            None,
            None,
        );
        db.collection::<UsageMeterRow>(USAGE_METER)
            .insert_one(&blocker)
            .await
            .unwrap();
        assert!(
            reserve_and_open_public(&db, &ctx, &wallet, layers.clone())
                .await
                .is_err()
        );
        assert_eq!(
            super::pool_tests::holds(&db).await,
            (0, Credits::ZERO, Credits::ZERO)
        );
        assert_eq!(
            db.collection::<PublicCallReservation>(CALLS)
                .find_one(doc! {"_id":&call.id})
                .await
                .unwrap()
                .unwrap()
                .state,
            PublicCallState::Prepared
        );
        db.collection::<UsageMeterRow>(USAGE_METER)
            .delete_one(doc! {"_id":blocker.id})
            .await
            .unwrap();
        let funded = reserve_and_open_public(&db, &ctx, &wallet, layers.clone())
            .await
            .unwrap();
        assert_eq!(
            funded.total_reserved_credits,
            Credits::from_pico(3).unwrap()
        );
        let durable = db
            .collection::<PublicCallReservation>(CALLS)
            .find_one(doc! {"_id":&call.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(durable.state, PublicCallState::Funded);
        assert_eq!(durable.meter_row_ids.len(), 1);
        assert!(
            reserve_and_open_public(&db, &ctx, &wallet, layers)
                .await
                .is_ok()
        );
        assert_eq!(
            super::pool_tests::holds(&db).await,
            (
                2,
                Credits::from_pico(3).unwrap(),
                Credits::from_pico(3).unwrap()
            )
        );
    }
}

#[cfg(test)]
mod allocation_tests;

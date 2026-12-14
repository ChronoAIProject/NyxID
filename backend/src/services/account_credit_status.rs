//! Account observations only: never provision, reconcile, reserve, or call a provider.
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credits::Credits,
        service_billing::BillingMetric,
        usage_allowance::{COLLECTION_NAME as ALLOWANCES, UsageAllowance},
        usage_allowance_period::{COLLECTION_NAME as PERIODS, UsageAllowancePeriod},
    },
    services::billing,
};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{Database, bson::doc, options::ReadConcern};
use serde::Serialize;
use std::collections::HashMap;

pub const READ_SCOPE: &str = "billing:credits:read";
pub const MAX_AGE_SECONDS: i64 = 300;
const MAX_ALLOWANCES: usize = 128;

#[derive(Serialize, utoipa::ToSchema)]
pub struct Allowance {
    pub id: String,
    pub service_id: String,
    pub metric: BillingMetric,
    pub available_quantity: i64,
    pub period_start: DateTime<Utc>,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Observation {
    pub version: u32,
    pub owner_id: String,
    /// Wallet state only; service-specific benefits do not imply global funding.
    pub wallet_status: &'static str,
    pub freshness: &'static str,
    pub observed_at: DateTime<Utc>,
    pub balance_synced_at: Option<DateTime<Utc>>,
    pub maximum_age_seconds: i64,
    pub available: Option<Credits>,
    pub unit: &'static str,
    pub fractional_digits: u8,
    pub allowances: Vec<Allowance>,
}

pub async fn observe(db: &Database, owner: &str) -> AppResult<Observation> {
    observe_for_service(db, owner, None)
        .await
        .map(|(obs, _)| obs)
}

/// Read model-eligible grants in the wallet snapshot. The public account
/// observation remains wallet-only and never scans grants.
pub(crate) async fn observe_for_service(
    db: &Database,
    owner: &str,
    service: Option<(&str, &str)>,
) -> AppResult<(Observation, Credits)> {
    // Determine audience membership before opening the read-only snapshot.
    let targets = billing::allowances::account_status_target_clauses(db, owner).await?;
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(ReadConcern::snapshot())
        .await?;
    let result: AppResult<(Observation, Credits)> = async {
        let wallet = db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"owner_id": owner})
            .session(&mut session)
            .await?;
        let definitions: Vec<UsageAllowance> = db
            .collection::<UsageAllowance>(ALLOWANCES)
            .find(doc! {"is_active": true, "$or": targets})
            .sort(doc! {"_id": 1})
            .limit((MAX_ALLOWANCES + 1) as i64)
            .session(&mut session)
            .await?
            .stream(&mut session)
            .try_collect()
            .await?;
        if definitions.len() > MAX_ALLOWANCES {
            return Err(AppError::Internal(
                "Account benefit observation exceeds its bound".into(),
            ));
        }
        let now = Utc::now();
        let windows: Vec<_> = definitions
            .into_iter()
            .map(|definition| {
                let window = billing::allowances::allowance_window(
                    definition.recurrence,
                    definition.created_at,
                    now,
                );
                let id = billing::allowances::period_id(&definition.id, owner, window.start);
                (definition, window, id)
            })
            .collect();
        let mut periods: HashMap<String, UsageAllowancePeriod> = if windows.is_empty() {
            HashMap::new()
        } else {
            db.collection::<UsageAllowancePeriod>(PERIODS)
                .find(doc! {
                    "_id": {"$in": windows.iter().map(|(_, _, id)| id.as_str()).collect::<Vec<_>>()},
                    "owner_user_id": owner,
                })
                .session(&mut session)
                .await?
                .stream(&mut session)
                .map_ok(|period| (period.id.clone(), period))
                .try_collect()
                .await?
        };
        let mut allowances = Vec::with_capacity(windows.len());
        for (definition, window, id) in windows {
            // Match admission's current-definition floor in memory, without writing a period.
            let available = periods
                .remove(&id)
                .map_or(definition.quantity, |mut period| {
                    period.total_quantity = definition.quantity.max(
                        period
                            .consumed_quantity
                            .saturating_add(period.reserved_quantity),
                    );
                    billing::allowances::available_period_quantity(&period)
                });
            allowances.push(Allowance {
                id: definition.id,
                service_id: definition.service_id,
                metric: definition.metric,
                available_quantity: available,
                period_start: window.start,
                resets_at: window.end,
            });
        }
        let (wallet_status, available, balance_synced_at, freshness) = match wallet {
            None => ("unconfigured", None, None, "current"),
            Some(wallet) => {
                let available = wallet.available_credits()?.max(Credits::ZERO);
                let freshness = if wallet.balance_synced_at > now
                    || (now - wallet.balance_synced_at).num_seconds() > MAX_AGE_SECONDS
                {
                    "stale"
                } else {
                    "current"
                };
                let status = if wallet.is_suspended() {
                    "suspended"
                } else if available > Credits::ZERO {
                    "available"
                } else {
                    "exhausted"
                };
                (
                    status,
                    Some(available),
                    Some(wallet.balance_synced_at),
                    freshness,
                )
            }
        };
        let mut grants = Credits::ZERO;
        if let Some((id, slug)) = service
            && freshness == "current" && matches!(wallet_status, "available" | "exhausted")
        {
            use crate::models::credit_grant::{CreditGrant, COLLECTION_NAME};
            let mut active = db.collection::<CreditGrant>(COLLECTION_NAME)
                .find(billing::grants::active_for_user_filter(owner, now))
                .session(&mut session).await?;
            while let Some(grant) = active.next(&mut session).await.transpose()? {
                if billing::grants::service_scope_applies(&grant.scope, Some(id), Some(slug)) {
                    grants = grants.checked_add(billing::service_limits::available_for_service(
                        &grant, Some(id), Some(slug),
                    )?)?;
                }
            }
        }
        Ok((Observation {
            version: 1,
            owner_id: owner.into(),
            wallet_status,
            freshness,
            observed_at: now,
            balance_synced_at,
            maximum_age_seconds: MAX_AGE_SECONDS,
            available,
            unit: "credits",
            fractional_digits: 12,
            allowances,
        }, grants))
    }
    .await;
    // No transaction has writes. Abort releases the snapshot without committing state.
    let _ = session.abort_transaction().await;
    result
}

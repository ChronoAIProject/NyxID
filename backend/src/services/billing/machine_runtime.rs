//! Read-only historical rate verification for retained Machine runtime usage.
//!
//! Hosted Remote Machines are removed; no new runtime quotes, runs, intervals
//! or rates are created. This module stays only so billing reconciliation can
//! verify the frozen `MachineRuntimeRate` and subscription binding for any
//! historical unacked `BillingMetric::MachineRunningSeconds` `usage_meter` row.
use mongodb::{Database, bson::doc};
use uuid::Uuid;

use super::lago_client::LagoApi;
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credits::Credits,
        machine_runtime_billing::{
            HISTORICAL_PROFILE_VERSION, MachineRuntimeRate, RATE_COLLECTION,
        },
        service_billing::{BillingMetric, PricingSyncStatus},
        usage_meter::UsageMeterRow,
    },
};

fn unavailable(reason: &str) -> AppError {
    AppError::BillingProviderUnavailable(reason.into())
}

fn validate_rate(rate: &MachineRuntimeRate) -> AppResult<()> {
    let valid_id = Uuid::parse_str(&rate.id).is_ok_and(|id| id.get_version_num() == 4);
    if !valid_id
        || rate.profile_version != HISTORICAL_PROFILE_VERSION
        || rate.metric != BillingMetric::MachineRunningSeconds
        || rate.credits_per_second <= Credits::ZERO
        || rate.credits_per_second.pico() > i128::from(i64::MAX)
        || rate.plan_code.is_empty()
        || rate.lago_metric_code
            != format!(
                "remote_machine_running_seconds_{}",
                rate.id.replace('-', "")
            )
    {
        return Err(unavailable("runtime price is invalid"));
    }
    Ok(())
}

async fn verify_provider(lago: &dyn LagoApi, rate: &MachineRuntimeRate) -> AppResult<()> {
    validate_rate(rate)?;
    let plan = lago
        .plan_rates(&rate.plan_code)
        .await
        .map_err(|_| unavailable("runtime price provider is unavailable"))?;
    let matches: Vec<_> = plan
        .rates
        .iter()
        .filter(|p| p.lago_metric_code == rate.lago_metric_code)
        .collect();
    if plan.rejected.contains(&rate.lago_metric_code) || matches.len() != 1 {
        return Err(unavailable(
            "runtime price is missing or invalid at provider",
        ));
    }
    let provider = matches[0];
    let pico = provider
        .credits_per_unit_pico
        .map(i128::from)
        .unwrap_or(i128::from(provider.credits_per_unit_micros) * 1_000_000);
    if pico != rate.credits_per_second.pico() {
        return Err(unavailable(
            "runtime provider price changed; accepted rate cannot be fulfilled",
        ));
    }
    Ok(())
}

/// Reconciliation must never send an accepted quantity to a differently priced
/// provider charge. Historical Machine usage returns the exact subscription
/// verified on the accepted plan; `None` is for ordinary service usage.
pub(in crate::services::billing) async fn verify_usage_provider_rate(
    db: &Database,
    lago: &dyn LagoApi,
    row: &UsageMeterRow,
) -> AppResult<Option<super::usage_delivery::UsageTarget>> {
    if row.metric != BillingMetric::MachineRunningSeconds {
        return Ok(None);
    }
    let rate = db
        .collection::<MachineRuntimeRate>(RATE_COLLECTION)
        .find_one(doc! {"lago_metric_code": &row.lago_metric_code})
        .await?
        .ok_or_else(|| unavailable("accepted runtime rate missing"))?;
    if row.funding.as_ref().and_then(|f| f.settlement_rate) != Some(rate.credits_per_second)
        || rate.sync_status != PricingSyncStatus::Synced
    {
        return Err(unavailable("accepted runtime settlement price mismatch"));
    }
    verify_provider(lago, &rate).await?;
    let wallet_id = row
        .wallet_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| unavailable("runtime usage wallet binding missing"))?;
    let wallet = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id": wallet_id, "owner_id": &row.billing_owner_id})
        .await?
        .ok_or_else(|| unavailable("runtime usage wallet binding changed"))?;
    let subscription_id = wallet
        .lago_subscription_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| unavailable("runtime usage subscription binding missing"))?;
    if wallet.lago_customer_id.trim().is_empty() {
        return Err(unavailable("runtime usage customer binding missing"));
    }
    let subscription = lago
        .runtime_subscription(subscription_id)
        .await
        .map_err(|_| unavailable("runtime usage subscription could not be verified"))?;
    if subscription.external_id != subscription_id
        || subscription.external_customer_id != wallet.lago_customer_id
        || subscription.plan_code != rate.plan_code
        || subscription.status != "active"
    {
        return Err(unavailable("runtime usage subscription binding changed"));
    }
    Ok(Some(super::usage_delivery::UsageTarget {
        customer_id: subscription.external_customer_id,
        subscription_id: subscription.external_id,
    }))
}

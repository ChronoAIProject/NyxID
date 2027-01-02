use mongodb::{Database, bson::doc};

use crate::{
    errors::AppResult,
    models::{
        billing_wallet::BillingWallet,
        sandbox_rate_card::{COLLECTION_NAME as RATES, SandboxRateCard},
        sandbox_usage::{
            Application, FactApplicationStatus, PriceSegment, ProviderTarget,
            application::COLLECTION_NAME as APPLICATIONS,
        },
        service_billing::{BillingMetric, PricingSyncStatus},
        usage_meter::{BillingLayer, UsageMeterRow, UsageStatus},
    },
    services::billing::{
        lago_client::LagoApi, sandbox_rates, sandbox_runtime, usage_delivery::UsageTarget,
    },
};

use super::pricing::invalid_price;

pub(super) fn target(wallet: &BillingWallet, plan_code: &str) -> AppResult<ProviderTarget> {
    let provider_wallet_id = wallet
        .lago_wallet_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(invalid_price)?;
    let subscription_id = wallet
        .lago_subscription_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(invalid_price)?;
    if wallet.lago_customer_id.is_empty() || plan_code.is_empty() {
        return Err(invalid_price());
    }
    Ok(ProviderTarget {
        wallet_id: wallet.id.clone(),
        provider_wallet_id: provider_wallet_id.into(),
        customer_id: wallet.lago_customer_id.clone(),
        subscription_id: subscription_id.into(),
        plan_code: plan_code.into(),
    })
}

pub(super) async fn verify_card(
    db: &Database,
    lago: &dyn LagoApi,
    target: &ProviderTarget,
    card: &SandboxRateCard,
) -> AppResult<()> {
    if card.plan_code != target.plan_code || card.sync_status != PricingSyncStatus::Synced {
        return Err(invalid_price());
    }
    if let Err(error) = sandbox_runtime::verify_provider_prices(
        lago,
        &target.customer_id,
        &target.subscription_id,
        &target.plan_code,
        &card.prices,
    )
    .await
    {
        sandbox_rates::request_resync(db, &card.id).await?;
        return Err(error);
    }
    Ok(())
}

pub(super) async fn verify_wallet(lago: &dyn LagoApi, target: &ProviderTarget) -> AppResult<()> {
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        lago.verify_sandbox_wallet(&target.customer_id, &target.provider_wallet_id),
    )
    .await
    .map_err(|_| invalid_price())?
}

pub(in crate::services::billing) async fn verify_delivery(
    db: &Database,
    lago: &dyn LagoApi,
    row: &UsageMeterRow,
) -> AppResult<UsageTarget> {
    let application = db.collection::<Application>(APPLICATIONS)
        .find_one(doc! {"_id": &row.billing_request_id, "owner_id": &row.billing_owner_id, "metric":row.metric.as_str()})
        .await?.filter(|application| application.status == FactApplicationStatus::Applied)
        .ok_or_else(invalid_price)?;
    let target = application.target.as_ref().ok_or_else(invalid_price)?;
    let delivery = application
        .deliveries
        .iter()
        .find(|delivery| delivery.row_id == row.id)
        .ok_or_else(invalid_price)?;
    let price = &application
        .cumulative
        .get(delivery.segment)
        .ok_or_else(invalid_price)?
        .price;
    let funding = row.funding.as_ref().ok_or_else(invalid_price)?;
    if row.transaction_id != row.id
        || row.quantity != Some(delivery.quantity)
        || row.finalized_at.map(|at| at.timestamp()) != Some(price.end_ms / 1000 - 1)
        || row.wallet_id.as_deref() != Some(target.wallet_id.as_str())
        || row.service_id.as_deref() != Some(application.service_id.as_str())
        || row.lago_metric_code != price.lago_metric_code
        || row.layer != BillingLayer::Platform
        || row.status != UsageStatus::Finalized
        || !row.released
        || !funding.settled
        || funding.lago_billable_quantity_micros != delivery.wallet_quantity_micros
        || funding.lago_carry_id != delivery.carry_id
        || funding.grant_consumptions != delivery.grants
        || funding.wallet_funded != Some(delivery.base)
        || funding.settlement_rate != Some(price.rate)
        || funding.wallet_tax_credits != Some(delivery.tax)
        || funding.wallet_charge_credits != Some(delivery.base.checked_add(delivery.tax)?)
    {
        return Err(invalid_price());
    }
    let card = db
        .collection::<SandboxRateCard>(RATES)
        .find_one(doc! {"_id": &price.rate_card_id})
        .await?
        .ok_or_else(invalid_price)?;
    verify_pin(&card, row.metric, price)?;
    verify_wallet(lago, target).await?;
    verify_card(db, lago, target, &card).await?;
    Ok(UsageTarget {
        customer_id: target.customer_id.clone(),
        subscription_id: target.subscription_id.clone(),
    })
}

pub(super) fn verify_pin(
    card: &SandboxRateCard,
    metric: BillingMetric,
    price: &PriceSegment,
) -> AppResult<()> {
    if card.version != price.rate_card_version
        || card.id != price.rate_card_id
        || !card.prices.iter().any(|rate| {
            rate.metric == metric
                && rate.lago_metric_code == price.lago_metric_code
                && rate.credits_per_unit == price.rate
        })
    {
        return Err(invalid_price());
    }
    Ok(())
}

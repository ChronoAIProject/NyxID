use chrono::{DateTime, Utc};
use mongodb::{ClientSession, Database, bson::doc};
use uuid::Uuid;

use crate::{
    errors::AppResult,
    models::{
        billing_wallet::BillingWallet,
        credits::Credits,
        sandbox_usage::{
            APPLICATIONS, Application, ApplicationDelivery, FACT_HEADS, FactApplicationStatus,
            FactHead, PriceSegment, PricedQuantity, ProviderTarget,
        },
        service_billing::BillingMetric,
        usage_meter::{COLLECTION_NAME as METER, UsageFunding, UsageMeterRow, UsageStatus},
    },
    services::billing::{ledger, sandbox_financial_revision},
};

use super::{Error, contract::Event, facts::Fact, pricing};

pub(in crate::services::billing) const RAW_ORIGIN: &str = "raw_usage_v2";

pub(in crate::services::billing) fn is_raw_origin(row: &UsageMeterRow) -> bool {
    row.operation.as_deref() == Some(RAW_ORIGIN)
        && super::sandbox_runtime::METRICS.contains(&row.metric)
}

pub(in crate::services::billing) struct MetricApplication<'a> {
    pub(in crate::services::billing) event: &'a Event,
    pub(in crate::services::billing) event_digest: &'a str,
    pub(in crate::services::billing) completeness_digest: &'a str,
    pub(in crate::services::billing) fact: &'a Fact,
    pub(in crate::services::billing) metric: BillingMetric,
    pub(in crate::services::billing) service_id: &'a str,
    pub(in crate::services::billing) policy_epoch: &'a str,
    pub(in crate::services::billing) target: &'a ProviderTarget,
    pub(in crate::services::billing) wallet: &'a BillingWallet,
    pub(in crate::services::billing) prices: Vec<PriceSegment>,
}

pub(in crate::services::billing) async fn apply_in_session(
    db: &Database,
    session: &mut ClientSession,
    input: MetricApplication<'_>,
) -> Result<FactApplicationStatus, Error> {
    let MetricApplication {
        event,
        event_digest,
        completeness_digest,
        fact,
        metric,
        service_id,
        policy_epoch,
        target,
        wallet,
        prices,
    } = input;
    let owner = wallet.owner_id.as_str();
    let applications = db.collection::<Application>(APPLICATIONS);
    let heads = db.collection::<FactHead>(FACT_HEADS);
    let key = doc! {"producer_namespace":&event.producer_namespace,"fact_id":fact.id(),"metric":metric.as_str()};
    let mut application_key = key.clone();
    application_key.insert("evidence_revision", fact.evidence_revision.bson());
    let source_keys = pricing::source_keys(event, fact, metric)?;
    let head = heads.find_one(key).session(&mut *session).await?;

    if let Some(head) = &head
        && (head.source_keys != source_keys
            || head.owner_id != owner
            || head.service_id != service_id
            || head.start_ms != fact.start_ms.bson()
            || head.end_ms != fact.end_ms.bson())
    {
        return Err(Error::PayloadConflict);
    }
    if let Some(saved) = applications
        .find_one(application_key)
        .session(&mut *session)
        .await?
    {
        if saved.event_digest != event_digest
            || saved.owner_id != owner
            || saved.service_id != service_id
        {
            return Err(Error::PayloadConflict);
        }
        return Ok(saved.status);
    }

    let (epoch, pinned, previous) = match head.as_ref() {
        Some(head)
            if head.evidence_revision.checked_add(1) == Some(fact.evidence_revision.bson()) =>
        {
            let prior = applications
                .find_one(doc! {"_id":&head.application_id})
                .session(&mut *session)
                .await?
                .ok_or(Error::Unavailable)?;
            if prior.status != head.status
                || prior.evidence_revision != head.evidence_revision
                || prior.owner_id != owner
                || prior.service_id != service_id
                || prior.target.as_ref().is_some_and(|prior| prior != target)
            {
                return Err(Error::PayloadConflict);
            }
            let pinned = prior
                .cumulative
                .iter()
                .map(|priced| priced.price.clone())
                .collect();
            (prior.policy_epoch, pinned, prior.cumulative)
        }
        None if fact.evidence_revision.0 == 1 => (policy_epoch.to_owned(), prices, Vec::new()),
        _ => return Err(Error::Unavailable),
    };
    if head.is_none()
        && heads.find_one(doc! {"producer_namespace":&event.producer_namespace,"source_keys":{"$in":&source_keys}})
            .session(&mut *session).await?.is_some()
    {
        return Err(Error::PayloadConflict);
    }
    let cumulative = pricing::price(
        fact.start_ms.bson(),
        fact.end_ms.bson(),
        pricing::quantity(fact, metric)?,
        pinned,
    )?;
    let status = if cumulative.is_empty() {
        FactApplicationStatus::Shadow
    } else {
        FactApplicationStatus::Applied
    };
    let id = Uuid::new_v4().to_string();
    let mut application = Application {
        id: id.clone(),
        producer_namespace: event.producer_namespace.clone(),
        fact_id: fact.id().into(),
        evidence_revision: fact.evidence_revision.bson(),
        metric,
        policy_epoch: epoch,
        event_digest: event_digest.into(),
        completeness_digest: completeness_digest.into(),
        owner_id: owner.into(),
        service_id: service_id.into(),
        target: (status == FactApplicationStatus::Applied).then(|| target.clone()),
        status,
        cumulative,
        deliveries: Vec::new(),
    };

    let mut adjustment = Credits::ZERO;
    for (index, priced) in application.cumulative.iter().enumerate() {
        let before = previous.get(index);
        let (quantity, base, tax) = delta(priced, before)?;
        if quantity == 0 && base == Credits::ZERO && tax == Credits::ZERO {
            continue;
        }
        let row = new_meter_row(&application, priced, target, quantity, base, tax)?;
        db.collection::<UsageMeterRow>(METER)
            .insert_one(&row)
            .session(&mut *session)
            .await?;
        append_ledger(db, session, &row, base, tax).await?;
        adjustment = adjustment.checked_add(base.checked_add(tax)?)?;
        application.deliveries.push(ApplicationDelivery {
            row_id: row.id,
            segment: index,
            quantity,
            base,
            tax,
        });
    }
    applications
        .insert_one(&application)
        .session(&mut *session)
        .await?;
    let next = FactHead {
        id: head
            .as_ref()
            .map_or_else(|| Uuid::new_v4().to_string(), |head| head.id.clone()),
        producer_namespace: event.producer_namespace.clone(),
        fact_id: fact.id().into(),
        metric,
        source_keys,
        owner_id: owner.into(),
        service_id: service_id.into(),
        start_ms: fact.start_ms.bson(),
        end_ms: fact.end_ms.bson(),
        evidence_revision: fact.evidence_revision.bson(),
        application_id: id,
        status,
    };
    if let Some(head) = head {
        let replaced = heads
            .replace_one(
                doc! {"_id":head.id,"evidence_revision":head.evidence_revision},
                &next,
            )
            .session(&mut *session)
            .await?;
        if replaced.modified_count != 1 {
            return Err(Error::Unavailable);
        }
    } else {
        heads.insert_one(&next).session(&mut *session).await?;
    }
    if status == FactApplicationStatus::Applied {
        sandbox_financial_revision::apply_pending_in_session(db, session, wallet, adjustment)
            .await?;
    }
    Ok(status)
}

fn delta(
    priced: &PricedQuantity,
    before: Option<&PricedQuantity>,
) -> AppResult<(i64, Credits, Credits)> {
    let quantity = priced
        .quantity
        .checked_sub(before.map_or(0, |row| row.quantity))
        .ok_or_else(pricing::invalid_price)?;
    let base = priced
        .base
        .checked_sub(before.map_or(Credits::ZERO, |row| row.base))?;
    let tax = priced
        .tax
        .checked_sub(before.map_or(Credits::ZERO, |row| row.tax))?;
    Ok((quantity, base, tax))
}

fn new_meter_row(
    application: &Application,
    priced: &PricedQuantity,
    target: &ProviderTarget,
    quantity: i64,
    base: Credits,
    tax: Credits,
) -> AppResult<UsageMeterRow> {
    let now = Utc::now();
    let row = super::super::meter::new_meter_row(now);
    let id = row.id.clone();
    let finalized_at = DateTime::from_timestamp(priced.price.end_ms / 1000 - 1, 0)
        .ok_or_else(pricing::invalid_price)?;
    let funding = UsageFunding {
        wallet_only: true,
        settlement_rate: Some(priced.price.rate),
        settled: true,
        wallet_charge_credits: Some(base.checked_add(tax)?),
        tax_accounting: true,
        applied_tax: priced.price.tax.clone(),
        wallet_tax_credits: Some(tax),
        total_charge: Some(base),
        wallet_funded: Some(base),
        settled_at: Some(now),
        ..UsageFunding::default()
    };
    Ok(UsageMeterRow {
        id: id.clone(),
        transaction_id: id,
        billing_request_id: application.id.clone(),
        billing_owner_id: application.owner_id.clone(),
        wallet_id: Some(target.wallet_id.clone()),
        actor_user_id: application.owner_id.clone(),
        service_id: Some(application.service_id.clone()),
        service_slug: Some(super::super::sandbox_settings::CMA_SLUG.into()),
        metric: application.metric,
        lago_metric_code: priced.price.lago_metric_code.clone(),
        operation: Some(RAW_ORIGIN.into()),
        funding: Some(funding),
        quantity: Some(quantity),
        status: UsageStatus::Finalized,
        forwarded: true,
        released: true,
        finalized_at: Some(finalized_at),
        ..row
    })
}

async fn append_ledger(
    db: &Database,
    session: &mut ClientSession,
    row: &UsageMeterRow,
    base: Credits,
    tax: Credits,
) -> AppResult<()> {
    let wallet = format!("wallet:{}", row.billing_owner_id);
    let mut postings = Vec::new();
    for (account, amount) in [
        (format!("usage:{}", row.id), base),
        (format!("tax:usage:{}", row.billing_owner_id), tax),
    ] {
        if amount < Credits::ZERO {
            postings.extend(ledger::transfer(wallet.clone(), account, -amount));
        } else {
            postings.extend(ledger::transfer(account, wallet.clone(), amount));
        }
    }
    if postings.is_empty() {
        return Ok(());
    }
    ledger::append_in_session(
        db,
        session,
        ledger::exact_entry(
            &row.billing_owner_id,
            &row.id,
            "usage_settled",
            format!("usage-settled:{}", row.id),
            postings,
            Some(row),
        ),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correction_decreases_cumulative_charge_at_the_original_price() {
        let original = PriceSegment {
            start_ms: 10_000,
            end_ms: 20_000,
            rate_card_id: "rate-fixture".into(),
            rate_card_version: 7,
            lago_metric_code: "metric-fixture".into(),
            rate: Credits::from_pico(1000).unwrap(),
            tax: Some(crate::services::billing::taxes::zero_snapshot()),
        };
        let applied = pricing::price(0, 20_000, 20_000, vec![original.clone()]).unwrap();
        let corrected = pricing::price(0, 20_000, 16_000, vec![original]).unwrap();

        assert_eq!(corrected[0].price.rate_card_version, 7);
        let (quantity, base, tax) = delta(&corrected[0], applied.first()).unwrap();
        assert_eq!((quantity, base.pico(), tax.pico()), (-2_000, -2_000_000, 0));
        let (quantity, base, tax) = delta(&corrected[0], corrected.first()).unwrap();
        assert_eq!((quantity, base, tax), (0, Credits::ZERO, Credits::ZERO));
    }
}

#[cfg(test)]
mod mongo_tests;

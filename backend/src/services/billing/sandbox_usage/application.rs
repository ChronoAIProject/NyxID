use chrono::{DateTime, Utc};
use mongodb::{ClientSession, Database, bson::doc};
use uuid::Uuid;

use crate::{
    errors::AppResult,
    models::{
        credits::Credits,
        sandbox_usage::{
            FactApplicationStatus, PriceSegment, PricedQuantity, ProviderTarget,
            application::{Application, COLLECTION_NAME as APPLICATIONS},
            fact_head::{COLLECTION_NAME as FACT_HEADS, FactHead},
        },
        usage_meter::{COLLECTION_NAME as METER, UsageFunding, UsageMeterRow, UsageStatus},
    },
    services::billing::{ledger, reconcile::ACKED_RETENTION_DAYS},
};

use super::{
    Error,
    contract::Event,
    delivery,
    facts::Fact,
    fingerprint,
    hold::{Hold, Reason},
    pricing,
    sandbox_runtime::METRICS,
};

#[cfg(test)]
use crate::{
    models::{billing_wallet::BillingWallet, service_billing::BillingMetric},
    services::billing::sandbox_financial_revision,
};

mod funding;
mod plan;
use plan::{MetricPlan, plan_metric};

#[cfg(test)]
tokio::task_local! {
    pub(in crate::services::billing) static EXPIRE_BEFORE_BOOKING: &'static str;
}

#[derive(Clone, Copy)]
pub(super) struct ApplicationContext<'a> {
    pub(super) event: &'a Event,
    pub(super) event_digest: &'a str,
    pub(super) completeness_digest: &'a str,
    pub(super) fact: &'a Fact,
    pub(super) service_id: &'a str,
    pub(super) policy_epoch: &'a str,
    pub(super) target: Option<&'a ProviderTarget>,
    pub(super) owner_id: &'a str,
}

#[derive(serde::Serialize)]
pub(super) struct FactPlan {
    metrics: Vec<MetricPlan>,
    adjustment: Credits,
}

impl FactPlan {
    pub(super) async fn read(
        db: &Database,
        mut session: Option<&mut ClientSession>,
        context: ApplicationContext<'_>,
        prices: [Vec<PriceSegment>; METRICS.len()],
    ) -> Result<Self, Error> {
        let mut metrics = Vec::with_capacity(METRICS.len());
        let mut adjustment = Credits::ZERO;
        for (metric, segments) in METRICS.into_iter().zip(prices) {
            let planned = plan_metric(db, session.as_deref_mut(), context, metric, segments).await;
            let planned = if matches!(planned, Err(Error::PayloadConflict)) {
                planned.hold(Reason::LineageInvalid)
            } else {
                planned
            }?;
            adjustment = adjustment
                .checked_add(planned.adjustment)
                .map_err(Error::from)
                .hold(Reason::FactOverBuffer)?;
            metrics.push(planned);
        }
        Ok(Self {
            metrics,
            adjustment,
        })
    }

    pub(super) fn commitment(&self) -> Result<String, Error> {
        Ok(fingerprint(self)?)
    }

    pub(super) fn adjustment(&self) -> Credits {
        self.adjustment
    }

    pub(super) fn has_new_financial_application(&self) -> bool {
        self.metrics.iter().any(|metric| {
            !metric.replayed && metric.application.status == FactApplicationStatus::Applied
        })
    }

    pub(super) async fn persist(
        self,
        db: &Database,
        session: &mut ClientSession,
        fact: &Fact,
    ) -> Result<bool, Error> {
        let mut applied = false;
        for metric in self.metrics {
            applied |=
                persist_metric(db, session, fact, metric).await? == FactApplicationStatus::Applied;
        }
        Ok(applied)
    }
}

#[cfg(test)]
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

#[cfg(test)]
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
    let context = ApplicationContext {
        event,
        event_digest,
        completeness_digest,
        fact,
        service_id,
        policy_epoch,
        target: Some(target),
        owner_id: &wallet.owner_id,
    };
    let plan = plan_metric(db, Some(session), context, metric, prices).await?;
    let adjustment = plan.adjustment;
    let should_update_pending =
        !plan.replayed && plan.application.status == FactApplicationStatus::Applied;
    let status = persist_metric(db, session, fact, plan).await?;
    if should_update_pending {
        sandbox_financial_revision::apply_pending_in_session(
            db,
            session,
            &wallet.owner_id,
            target,
            adjustment,
            Some(Credits::ZERO),
        )
        .await?;
    }
    Ok(status)
}

async fn persist_metric(
    db: &Database,
    session: &mut ClientSession,
    fact: &Fact,
    plan: MetricPlan,
) -> Result<FactApplicationStatus, Error> {
    let MetricPlan {
        replayed,
        mut application,
        head,
        source_keys,
        ..
    } = plan;
    let status = application.status;
    if replayed {
        return Ok(status);
    }

    application.id = Uuid::new_v4().to_string();
    for index in 0..application.deliveries.len() {
        let delivery = &application.deliveries[index];
        let slice = &application.cumulative[delivery.segment];
        let target = application.target.as_ref().ok_or(Error::Unavailable)?;
        let row = new_meter_row(&application, slice, target, delivery)?;
        db.collection::<UsageMeterRow>(METER)
            .insert_one(&row)
            .session(&mut *session)
            .await?;
        if delivery.base != Credits::ZERO || delivery.tax != Credits::ZERO {
            ledger::append_in_session(
                db,
                session,
                ledger::usage_settlement_entry(&row, delivery.base, delivery.tax),
            )
            .await?;
        }
        funding::journal_grants(db, session, &row, &delivery.grants).await?;
        application.deliveries[index].row_id = row.id;
    }
    db.collection::<Application>(APPLICATIONS)
        .insert_one(&application)
        .session(&mut *session)
        .await?;
    let heads = db.collection::<FactHead>(FACT_HEADS);
    let next = FactHead {
        id: head
            .as_ref()
            .map_or_else(|| Uuid::new_v4().to_string(), |head| head.id.clone()),
        producer_namespace: application.producer_namespace,
        fact_id: application.fact_id,
        metric: application.metric,
        source_keys,
        owner_id: application.owner_id,
        service_id: application.service_id,
        start_ms: fact.start_ms.bson(),
        end_ms: fact.end_ms.bson(),
        evidence_revision: application.evidence_revision,
        application_id: application.id,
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
    Ok(status)
}

fn new_meter_row(
    application: &Application,
    priced: &PricedQuantity,
    target: &ProviderTarget,
    delivery: &crate::models::sandbox_usage::ApplicationDelivery,
) -> AppResult<UsageMeterRow> {
    let now = Utc::now();
    let row = super::super::meter::new_meter_row(now);
    let id = row.id.clone();
    let finalized_at = DateTime::from_timestamp(priced.price.end_ms / 1000 - 1, 0)
        .ok_or_else(pricing::invalid_price)?;
    let (base, tax) = (delivery.base, delivery.tax);
    let gift = Credits::checked_sum(delivery.grants.iter().map(|g| g.amount))?;
    let lago_acked = delivery.wallet_quantity_micros == Some(0);
    let funding = UsageFunding {
        wallet_only: delivery.grants.is_empty(),
        grant_consumptions: delivery.grants.clone(),
        grant_funded: Some(gift),
        lago_billable_quantity_micros: delivery.wallet_quantity_micros,
        lago_carry_id: delivery.carry_id.clone(),
        settlement_rate: Some(priced.price.rate),
        settled: true,
        wallet_charge_credits: Some(base.checked_add(tax)?),
        tax_accounting: true,
        applied_tax: priced.price.tax.clone(),
        wallet_tax_credits: Some(tax),
        total_charge: Some(base.checked_add(gift)?),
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
        operation: Some(delivery::RAW_ORIGIN.into()),
        funding: Some(funding),
        quantity: Some(delivery.quantity),
        lago_acked,
        expires_at: lago_acked.then(|| now + chrono::Duration::days(ACKED_RETENTION_DAYS)),
        status: UsageStatus::Finalized,
        forwarded: true,
        released: true,
        finalized_at: Some(finalized_at),
        ..row
    })
}

#[cfg(test)]
mod tests {
    use super::{plan::delta, *};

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

use mongodb::{ClientSession, Database, bson::doc};
use serde::Serialize;

use crate::{
    errors::AppResult,
    models::{
        credits::Credits,
        sandbox_usage::{
            FactApplicationStatus, PriceSegment, PricedQuantity,
            application::{Application, ApplicationDelivery, COLLECTION_NAME as APPLICATIONS},
            fact_head::{COLLECTION_NAME as FACT_HEADS, FactHead},
        },
        service_billing::BillingMetric,
    },
};

use super::{ApplicationContext, Error, Hold, Reason, pricing};
use crate::services::billing::{
    sandbox_standing::{
        RestrictionHistory,
        rules::{Restriction, is_usage_waived},
    },
    sandbox_usage::hold::contention,
};

#[derive(Serialize)]
pub(super) struct MetricPlan {
    pub(super) replayed: bool,
    pub(super) previous: Vec<PricedQuantity>,
    pub(super) application: Application,
    pub(super) head: Option<FactHead>,
    pub(super) source_keys: Vec<String>,
    pub(super) adjustment: Credits,
}

pub(super) async fn plan_metric(
    db: &Database,
    mut session: Option<&mut ClientSession>,
    context: ApplicationContext<'_>,
    metric: BillingMetric,
    prices: Vec<PriceSegment>,
) -> Result<MetricPlan, Error> {
    let ApplicationContext {
        event,
        event_digest,
        completeness_digest,
        fact,
        service_id,
        policy_epoch,
        target,
        owner_id: owner,
    } = context;
    let applications = db.collection::<Application>(APPLICATIONS);
    let heads = db.collection::<FactHead>(FACT_HEADS);
    let key = doc! {"producer_namespace":&event.producer_namespace,"fact_id":fact.id(),"metric":metric.as_str()};
    let mut application_key = key.clone();
    application_key.insert("evidence_revision", fact.evidence_revision.bson());
    let source_keys = pricing::source_keys(event, fact, metric)?;
    let head = match session.as_deref_mut() {
        Some(session) => heads.find_one(key).session(session).await?,
        None => heads.find_one(key).await?,
    };

    if let Some(head) = &head
        && (head.source_keys != source_keys
            || head.owner_id != owner
            || head.service_id != service_id
            || head.start_ms != fact.start_ms.bson()
            || head.end_ms != fact.end_ms.bson())
    {
        return Err(Error::PayloadConflict);
    }
    let saved = match session.as_deref_mut() {
        Some(session) => {
            applications
                .find_one(application_key)
                .session(session)
                .await?
        }
        None => applications.find_one(application_key).await?,
    };
    if let Some(saved) = saved {
        if saved.event_digest != event_digest
            || saved.owner_id != owner
            || saved.service_id != service_id
        {
            return Err(Error::PayloadConflict);
        }
        return Ok(MetricPlan {
            replayed: true,
            previous: Vec::new(),
            application: saved,
            head,
            source_keys,
            adjustment: Credits::ZERO,
        });
    }

    let (epoch, pinned, previous) = match head.as_ref() {
        Some(head)
            if head.evidence_revision.checked_add(1) == Some(fact.evidence_revision.bson()) =>
        {
            let prior = applications.find_one(doc! {"_id":&head.application_id});
            let prior = match session.as_deref_mut() {
                Some(session) => prior.session(session).await?,
                None => prior.await?,
            }
            .ok_or(Error::Unavailable)?;
            if prior.status != head.status
                || prior.evidence_revision != head.evidence_revision
                || prior.owner_id != owner
                || prior.service_id != service_id
                || prior
                    .target
                    .as_ref()
                    .is_some_and(|prior| Some(prior) != target)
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
    if head.is_none() {
        let occupied = heads.find_one(doc! {
            "producer_namespace":&event.producer_namespace,"source_keys":{"$in":&source_keys},
        });
        let occupied = match session.as_deref_mut() {
            Some(session) => occupied.session(session).await?,
            None => occupied.await?,
        };
        if occupied.is_some() {
            return Err(Error::PayloadConflict);
        }
    }
    let mut cumulative = pricing::price(
        fact.start_ms.bson(),
        fact.end_ms.bson(),
        pricing::quantity(fact, metric).hold(Reason::FactOverBuffer)?,
        pinned,
    )
    .hold(Reason::FactOverBuffer)?;
    if metric == BillingMetric::SandboxDiskGibSeconds && !cumulative.is_empty() {
        let history = RestrictionHistory::read(db, session, owner).await?;
        let allocation = fact.allocated.ok_or(Error::Invalid)?;
        let overlaps = |periods: &[Restriction], sticky| {
            is_usage_waived(
                allocation,
                fact.uptime_ms,
                fact.start_ms.bson(),
                fact.end_ms.bson(),
                periods,
                sticky,
            )
        };
        if overlaps(
            &history.periods,
            previous.iter().any(|p| p.waived_reason.is_some()),
        ) {
            for priced in &mut cumulative {
                priced.gross_waived_base = Some(std::mem::take(&mut priced.base));
                priced.gross_waived_tax = Some(std::mem::take(&mut priced.tax));
                priced.waived_reason = Some("paused_disk_while_restricted".into());
            }
        } else if let Some(crossing) = history.crossing
            && overlaps(
                &[Restriction {
                    start_ms: crossing.at_ms,
                    end_ms: None,
                }],
                false,
            )
        {
            return Err(contention().into());
        }
    }
    let status = if cumulative.is_empty() {
        FactApplicationStatus::Shadow
    } else {
        FactApplicationStatus::Applied
    };
    let target = match status {
        FactApplicationStatus::Shadow => None,
        FactApplicationStatus::Applied => Some(target.ok_or(Error::Unavailable)?.clone()),
    };
    let mut application = Application {
        id: String::new(),
        producer_namespace: event.producer_namespace.clone(),
        fact_id: fact.id().into(),
        evidence_revision: fact.evidence_revision.bson(),
        metric,
        policy_epoch: epoch,
        event_digest: event_digest.into(),
        completeness_digest: completeness_digest.into(),
        owner_id: owner.into(),
        service_id: service_id.into(),
        target,
        status,
        cumulative,
        deliveries: Vec::new(),
    };

    let mut adjustment = Credits::ZERO;
    for (index, priced) in application.cumulative.iter().enumerate() {
        let (quantity, base, tax) = delta(priced, previous.get(index))?;
        if quantity == 0 && base == Credits::ZERO && tax == Credits::ZERO {
            continue;
        }
        adjustment = base
            .checked_add(tax)
            .and_then(|change| adjustment.checked_add(change))
            .map_err(Error::from)
            .hold(Reason::FactOverBuffer)?;
        application.deliveries.push(ApplicationDelivery {
            row_id: String::new(),
            grants: Vec::new(),
            wallet_quantity_micros: None,
            carry_id: None,
            segment: index,
            quantity,
            base,
            tax,
        });
    }
    Ok(MetricPlan {
        replayed: false,
        previous,
        application,
        head,
        source_keys,
        adjustment,
    })
}

pub(super) fn delta(
    priced: &PricedQuantity,
    before: Option<&PricedQuantity>,
) -> AppResult<(i64, Credits, Credits)> {
    // Keep the full reported quantity in the application. Delivery and
    // corrections use only what was billed, including when runtime is added.
    let billed = |p: &PricedQuantity| {
        if p.waived_reason.is_some() {
            0
        } else {
            p.quantity
        }
    };
    let quantity = billed(priced)
        .checked_sub(before.map_or(0, billed))
        .ok_or_else(pricing::invalid_price)?;
    let base = priced
        .base
        .checked_sub(before.map_or(Credits::ZERO, |row| row.base))?;
    // Admission compares like-for-like all-wallet prices. The committed
    // wallet tax is computed again on the live split after admission.
    let prior_tax = match before {
        Some(p) if p.wallet_base.is_some() => crate::services::billing::taxes::tax_half_up(
            p.base,
            p.price
                .tax
                .as_ref()
                .ok_or_else(pricing::invalid_price)?
                .rate_percent,
        )?,
        Some(p) => p.tax,
        None => Credits::ZERO,
    };
    let tax = priced.tax.checked_sub(prior_tax)?;
    Ok((quantity, base, tax))
}

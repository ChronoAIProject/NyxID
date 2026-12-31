//! Page reads share one snapshot. Only a single-owner transaction can publish.
use super::super::{
    grants,
    sandbox_runtime::{METRICS, eligibility::require_provisioned_wallet},
    targets,
};
use super::*;
use crate::{
    models::{
        billing_wallet::BillingWallet,
        credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant},
        usage_allowance::COLLECTION_NAME as ALLOWANCES,
        usage_meter::COLLECTION_NAME as METER,
        user::COLLECTION_NAME as USERS,
    },
    services::{feature_flag_service as flags, security_readiness_service},
};
use futures::TryStreamExt;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Default, Deserialize)]
pub(super) struct Previous {
    pub revision: i64,
    pub restricted_since_revision: Option<i64>,
    pub reason: Reason,
    #[serde(with = "crate::models::credits::whole::optional", default)]
    pub threshold: Option<Credits>,
}

pub(super) struct Decision {
    pub previous: Previous,
    pub answer: rules::Answer,
    pub history: RestrictionHistory,
    pub write_period: bool,
}

impl Decision {
    pub fn needs_observation(&self) -> bool {
        self.changed()
            || self.write_period
            || self.history.resolved_crossing(self.answer.reason).is_some()
    }

    pub fn changed(&self) -> bool {
        self.answer.reason != self.previous.reason
            || self.answer.threshold.is_some() != self.previous.threshold.is_some()
    }
}

pub(super) enum Evaluation {
    Ready(Box<Decision>),
    Refresh(Box<BillingWallet>, Option<String>),
    Check(Box<crossing::Check>),
    Unknown,
}

pub(super) struct Page {
    pub recheck: Option<String>,
    pub evaluations: HashMap<String, Evaluation>,
    pub spend: HashMap<String, Credits>,
}

// Sum signed gross wallet charges plus settled benefits once, regardless of
// downstream delivery state. Never include in-flight reservations.
async fn hourly(
    db: &Database,
    tx: &mut ClientSession,
    owners: &[&str],
    at: DateTime<Utc>,
) -> AppResult<HashMap<String, Credits>> {
    #[derive(Deserialize)]
    struct Sum {
        #[serde(rename = "_id")]
        owner: String,
        #[serde(with = "crate::models::credits::whole")]
        amount: Credits,
    }
    let mut totals: HashMap<_, _> = owners
        .iter()
        .map(|id| (id.to_string(), Credits::ZERO))
        .collect();
    if owners.is_empty() {
        return Ok(totals);
    }
    let filter = doc! {
        "billing_owner_id": {"$in": owners},
        "released": true,
        "funding.settled": true,
        "funding.settled_at": {
            "$gt": bson::DateTime::from_chrono(at - Duration::hours(1)),
            "$lte": bson::DateTime::from_chrono(at),
        },
    };
    let group = doc! {
        "_id": "$billing_owner_id",
        "amount": {"$sum": {"$add": [
            {"$ifNull": ["$funding.allowance_funded", 0]},
            {"$ifNull": ["$funding.grant_funded", 0]},
            {"$ifNull": ["$funding.wallet_charge_credits", 0]},
        ]}},
    };
    let mut rows = db
        .collection::<Document>(METER)
        .aggregate([doc! {"$match": filter}, doc! {"$group": group}])
        .session(&mut *tx)
        .await?;
    while let Some(row) = rows.next(&mut *tx).await.transpose()? {
        let sum: Sum = bson::from_document(row).map_err(|_| unknown())?;
        totals.insert(sum.owner, sum.amount.max(Credits::ZERO));
    }
    Ok(totals)
}

pub(in crate::services::billing) async fn unsupported_allowances(
    db: &Database,
    tx: &mut ClientSession,
    service: &str,
    people: &[&str],
) -> AppResult<HashSet<String>> {
    let mut unsupported = HashSet::new();
    let definitions = db.collection::<Document>(ALLOWANCES);
    let mut filter = doc! {"is_active":true,"metric":{"$in":bson::to_bson(&METRICS).map_err(|_|unknown())?},
    "$or":[{"service_id":service},{"service_slug":sandbox_settings::CMA_SLUG}]};
    if definitions
        .find_one(filter.clone())
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .is_none()
    {
        return Ok(unsupported);
    }
    for &owner in people {
        let audience = targets::active_person_targets_in_session(db, owner, Some(&mut *tx))
            .await?
            .ok_or_else(unknown)?;
        filter.insert("$and", vec![doc! {"$or":audience.clauses(owner)}]);
        if definitions
            .find_one(filter.clone())
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?
            .is_some()
        {
            tracing::warn!("Sandbox unit allowance requires joint standing and debit support");
            unsupported.insert(owner.to_owned());
        }
    }
    Ok(unsupported)
}

pub(super) async fn evaluate(
    db: &Database,
    tx: &mut ClientSession,
    settings: &SandboxBillingSettings,
    owners: &[&str],
    at: DateTime<Utc>,
    cache: &HashMap<String, Credits>,
    (payer, proof): (Option<&str>, Option<&crossing::Check>),
) -> AppResult<Page> {
    #[derive(Deserialize)]
    struct Person {
        #[serde(rename = "_id")]
        id: String,
    }
    let people: Vec<Person> = db
        .collection::<Person>(USERS)
        .find(
            doc! {"_id":{"$in":owners},"is_active":true,"deletion_requested_at":null,
            "$or":[{"user_type":"person"},{"user_type":{"$exists":false}}]},
        )
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .stream(&mut *tx)
        .try_collect()
        .await?;
    let ids: Vec<_> = people.iter().map(|p| p.id.as_str()).collect();
    let mut billed = flags::personal_batch_in_session(
        db,
        &ids,
        &[flags::BILLING_FLAG_KEY, flags::CMA_SANDBOX_BILLING_FLAG_KEY],
        Some(&mut *tx),
    )
    .await?;
    if let Some(selected) = payer {
        billed.retain(|id| id == selected);
    }
    let mut wallets: HashMap<String, Document> = db
        .collection::<Document>(WALLETS)
        .find(doc! {"owner_id":{"$in":owners}})
        .session(&mut *tx)
        .await?
        .stream(&mut *tx)
        .map_ok(|row| (row.get_str("owner_id").unwrap_or_default().to_owned(), row))
        .try_collect()
        .await?;
    let limit = settings
        .standing_low_limit_credits
        .filter(|v| *v > Credits::ZERO)
        .ok_or_else(unknown)?;
    let mut grants: HashMap<String, Vec<CreditGrant>> = HashMap::new();
    let mut unsupported = HashSet::new();
    let mut spend = HashMap::new();
    if !billed.is_empty() {
        let ids: Vec<_> = billed.iter().map(String::as_str).collect();
        unsupported = unsupported_allowances(db, tx, &settings.service_id, &ids).await?;
        let mut filter = grants::active_for_user_filter("", Some(at));
        filter.insert("recipient_user_id", doc! {"$in":&ids});
        let mut cursor = db
            .collection::<CreditGrant>(GRANTS)
            .find(filter)
            .session(&mut *tx)
            .await?;
        while let Some(g) = cursor.next(&mut *tx).await.transpose()? {
            grants
                .entry(g.recipient_user_id.clone())
                .or_default()
                .push(g);
        }
        let missing: Vec<_> = ids
            .into_iter()
            .filter(|id| !cache.contains_key(*id))
            .collect();
        spend = hourly(db, tx, &missing, at).await?;
    }
    let mut recheck = None;
    let mut evaluations = HashMap::new();
    let mut periods_active = None;
    for &owner in owners {
        let mut evaluate_one = || -> AppResult<Evaluation> {
            let mut row = wallets.remove(owner).unwrap_or_default();
            let history = RestrictionHistory::from_wallet(&row)?;
            let previous: Previous = match row.remove("cma_standing") {
                Some(v) => bson::from_bson(v).map_err(|_| unknown())?,
                None => Previous::default(),
            };
            if previous.revision < 0 {
                return Err(unknown());
            }
            let answer = if !billed.contains(owner) {
                rules::Answer::excluded(at)
            } else {
                if unsupported.contains(owner) {
                    return Ok(Evaluation::Unknown);
                }
                // BillingWallet defaults missing amounts to zero for legacy
                // readers. A missing settled balance cannot justify a pause.
                if !row.contains_key("balance_credits") {
                    return Ok(Evaluation::Unknown);
                }
                let baseline = row
                    .remove("cma_wallet_pair")
                    .and_then(|v| bson::from_bson(v).ok());
                let wallet: BillingWallet = bson::from_document(row).map_err(|_| unknown())?;
                require_provisioned_wallet(&wallet)?;
                let mut plan = rules::plan_cma(
                    at,
                    &settings.service_id,
                    &wallet,
                    grants.get(owner).map_or(&[], Vec::as_slice),
                )?;
                if payer == Some(owner) {
                    if let Some(check) =
                        history.confirmation(at, &previous, &mut plan, &wallet, baseline, proof)?
                    {
                        return Ok(Evaluation::Check(check));
                    }
                } else if history.crossing.is_some() {
                    return Ok(Evaluation::Unknown);
                }
                if plan.fresh_until(at).is_none() && at >= wallet.balance_synced_at {
                    // Only a locally recovered candidate can get past confirmation
                    // with a marker still present and no fresh proof.
                    let cancel = history.crossing.map(|c| c.token);
                    return Ok(Evaluation::Refresh(Box::new(wallet), cancel));
                }
                let spent = cache
                    .get(owner)
                    .or_else(|| spend.get(owner))
                    .ok_or_else(unknown)?;
                let answer = plan.answer(at, *spent, limit, previous.threshold)?;
                // Lago may still have been counting at the last positive refresh.
                // Recheck even if no further usage or hints arrive.
                if payer == Some(owner)
                    && history.crossing.is_none()
                    && answer.reason == Reason::Ok
                    && at - wallet.balance_synced_at >= Duration::seconds(60)
                {
                    recheck = Some(wallet.id);
                }
                answer
            };
            Ok(Evaluation::Ready(Box::new(Decision {
                previous,
                answer,
                history,
                write_period: false,
            })))
        };
        let mut evaluation = evaluate_one().unwrap_or(Evaluation::Unknown);
        if let Evaluation::Ready(decision) = &mut evaluation
            && decision.history.needs_transition(decision.answer.reason)
        {
            // Share one activation read within this snapshot only. A worker
            // preview never supplies evidence to the publishing transaction.
            if periods_active.is_none() {
                periods_active = Some(
                    security_readiness_service::sandbox_finance_activated_in_session(db, tx)
                        .await?,
                );
            }
            decision.write_period = periods_active == Some(true);
        }
        evaluations.insert(owner.to_owned(), evaluation);
    }
    Ok(Page {
        evaluations,
        spend,
        recheck,
    })
}

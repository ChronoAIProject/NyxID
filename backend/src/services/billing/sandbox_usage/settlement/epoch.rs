use std::collections::BTreeSet;

use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};

use crate::{
    models::{
        sandbox_usage::{
            application::{Application, COLLECTION_NAME as APPLICATIONS},
            event::{COLLECTION_NAME as EVENTS, EventRecord},
            fact_head::{COLLECTION_NAME as FACT_HEADS, FactHead},
            policy_epoch::{COLLECTION_NAME as POLICY_EPOCHS, PolicyEpoch},
        },
        service_billing::BillingMetric,
    },
    services::{billing::sandbox_runtime::METRICS, security_readiness_service},
};

use super::super::{
    Error,
    contract::{ParsedEvent, text, valid_digest},
    facts::Fact,
    fingerprint,
    hold::{Hold, Reason},
    policies::ACTIVATION_NOTICE,
};

pub(super) struct EpochSelection {
    pub(super) epoch: PolicyEpoch,
    pub(super) fence_sequence: i64,
    pub(super) prior: Vec<(BillingMetric, Application)>,
    pub(super) lineage: Vec<String>,
}

pub(super) async fn select(
    db: &Database,
    row: &EventRecord,
    parsed: &ParsedEvent,
    fact: &Fact,
    service_id: &str,
    mut session: Option<&mut ClientSession>,
) -> Result<EpochSelection, Error> {
    let owner = row.owner_id.as_deref().ok_or(Error::Unavailable)?;
    let namespace = &parsed.event.producer_namespace;
    let now = DateTime::now().timestamp_millis();
    let timeline = doc! {"account_ref":owner,"service_id":service_id};
    let mut prior = Vec::new();
    let mut lineage = Vec::new();
    let epoch = if fact.evidence_revision.0 == 1 {
        first_epoch(
            db,
            timeline,
            fact.start_ms.bson(),
            now,
            session.as_deref_mut(),
        )
        .await
    } else {
        let pinned = async {
            let mut pinned = None;
            for metric in METRICS {
                let (head, application) = predecessor(
                    db,
                    owner,
                    service_id,
                    namespace,
                    fact,
                    metric,
                    session.as_deref_mut(),
                )
                .await?;
                if pinned
                    .as_ref()
                    .is_some_and(|label| label != &application.policy_epoch)
                {
                    return Err(Error::Unavailable);
                }
                pinned = Some(application.policy_epoch.clone());
                lineage.push(fingerprint(&(&head, &application)).map_err(|_| Error::Invalid)?);
                prior.push((metric, application));
            }
            pinned.ok_or(Error::Unavailable)
        }
        .await
        .hold(Reason::LineageInvalid)?;
        let mut filter = timeline;
        filter.insert("policy_epoch", pinned);
        let epochs = db.collection::<PolicyEpoch>(POLICY_EPOCHS);
        let query = epochs.find_one(filter);
        match session.as_deref_mut() {
            Some(session) => query.session(session).await?,
            None => query.await?,
        }
        .ok_or(Error::Unavailable)
    }
    .hold(Reason::PolicyUnproven)?;
    if epoch.effective_at_ms > now || &epoch.producer_namespace != namespace || !valid_epoch(&epoch)
    {
        let reason = if epoch.effective_at_ms > now {
            Reason::PolicyUnproven
        } else if &epoch.producer_namespace != namespace {
            Reason::NamespaceMismatch
        } else if !valid_epoch_header(&epoch) {
            Reason::PolicyUnproven
        } else if epoch.stream_fences.is_empty() {
            Reason::StreamMissing
        } else {
            Reason::EvidenceUnproven
        };
        return Err(Error::Unavailable).hold(reason);
    }
    let fence = epoch
        .stream_fences
        .iter()
        .find(|fence| fence.stream_id == row.stream_id)
        .ok_or(Error::Unavailable)
        .hold(Reason::StreamMissing)?;
    if fence.sequence > 0 {
        let events = db.collection::<Document>(EVENTS);
        let event = events
            .find_one(doc! {
                "stream_id":&row.stream_id,"sequence":fence.sequence,"payload_digest":&fence.digest,
                "validation_status":"validated",
            })
            .projection(doc! {"_id":1});
        let validated = match session {
            Some(session) => event.session(session).await?,
            None => event.await?,
        };
        validated
            .ok_or(Error::Unavailable)
            .hold(Reason::EvidenceUnproven)?;
    }
    Ok(EpochSelection {
        fence_sequence: fence.sequence,
        epoch,
        prior,
        lineage,
    })
}

async fn first_epoch(
    db: &Database,
    mut timeline: Document,
    start: i64,
    now: i64,
    mut session: Option<&mut ClientSession>,
) -> Result<PolicyEpoch, Error> {
    timeline.insert("effective_at_ms", doc! {"$lte":start.min(now)});
    let latest = find_epoch(
        db,
        timeline.clone(),
        doc! {"effective_at_ms":-1},
        session.as_deref_mut(),
    )
    .await?;
    if let Some(epoch) = latest {
        return Ok(epoch);
    }
    // The first cutoff can split a fact that predates the policy timeline.
    timeline.insert("effective_at_ms", doc! {"$lte":now});
    find_epoch(db, timeline, doc! {"effective_at_ms":1}, session)
        .await?
        .ok_or(Error::Unavailable)
}

pub(super) async fn readiness_sample(
    db: &Database,
    service_id: &str,
    namespace: &str,
    payer: Option<&str>,
) -> Result<PolicyEpoch, Error> {
    let Some(active_since) =
        security_readiness_service::sandbox_finance_active_since(db, None).await?
    else {
        tracing::error!(
            "Sandbox debit startup refused because raw finance v5 activation is missing"
        );
        return Err(Error::Unavailable);
    };
    // A change of producer does not restart the account's pricing timeline.
    // Without a selection, check the one published timeline and its wallet.
    // This sample only establishes readiness. It grants no debit authority.
    let mut timeline = doc! {"service_id":service_id};
    if let Some(account) = payer {
        timeline.insert("account_ref", account);
    }
    let first = find_epoch(db, timeline, doc! {"effective_at_ms":1}, None)
        .await?
        .ok_or(Error::Unavailable)?;
    if payer.is_none()
        && db
            .collection::<Document>(POLICY_EPOCHS)
            .find_one(doc! {"service_id":service_id,"account_ref":{"$ne":&first.account_ref}})
            .projection(doc! {"_id":1})
            .await?
            .is_some()
    {
        return Err(Error::Unavailable);
    }
    let earliest_ms = (active_since + ACTIVATION_NOTICE).timestamp_millis();
    if first.effective_at_ms < earliest_ms {
        tracing::error!(
            "Sandbox debit startup refused because the first epoch precedes the ten-minute cutoff after raw finance v5 activation"
        );
        return Err(Error::Unavailable);
    }
    find_epoch(
        db,
        doc! {
            "service_id":service_id,"producer_namespace":namespace,"account_ref":&first.account_ref,
            "effective_at_ms":{"$lte":DateTime::now().timestamp_millis()},
        },
        doc! {"effective_at_ms":-1},
        None,
    )
    .await?
    .filter(valid_epoch)
    .ok_or(Error::Unavailable)
}

async fn find_epoch(
    db: &Database,
    filter: Document,
    sort: Document,
    session: Option<&mut ClientSession>,
) -> Result<Option<PolicyEpoch>, Error> {
    let epochs = db.collection::<PolicyEpoch>(POLICY_EPOCHS);
    let query = epochs.find_one(filter).sort(sort);
    Ok(match session {
        Some(session) => query.session(session).await?,
        None => query.await?,
    })
}

fn valid_epoch_header(epoch: &PolicyEpoch) -> bool {
    text(&epoch.policy_epoch) && epoch.effective_at_ms >= 0 && epoch.effective_at_ms % 1000 == 0
}

fn valid_epoch(epoch: &PolicyEpoch) -> bool {
    valid_epoch_header(epoch)
        && !epoch.stream_fences.is_empty()
        && epoch
            .stream_fences
            .iter()
            .all(|fence| fence.sequence >= 0 && valid_digest(&fence.digest))
        && epoch
            .stream_fences
            .iter()
            .map(|fence| &fence.stream_id)
            .collect::<BTreeSet<_>>()
            .len()
            == epoch.stream_fences.len()
}

async fn predecessor(
    db: &Database,
    owner: &str,
    service_id: &str,
    namespace: &str,
    fact: &Fact,
    metric: BillingMetric,
    mut session: Option<&mut ClientSession>,
) -> Result<(FactHead, Application), Error> {
    let heads = db.collection::<FactHead>(FACT_HEADS);
    let head = heads.find_one(doc! {
        "producer_namespace":namespace,"fact_id":fact.id(),"metric":metric.as_str(),
        "owner_id":owner,"service_id":service_id,
        "start_ms":fact.start_ms.bson(),"end_ms":fact.end_ms.bson(),
        "evidence_revision":fact.evidence_revision.bson()-1,
    });
    let head = match session.as_deref_mut() {
        Some(session) => head.session(session).await?,
        None => head.await?,
    }
    .ok_or(Error::Unavailable)?;
    let applications = db.collection::<Application>(APPLICATIONS);
    let prior = applications.find_one(doc! {
        "_id":&head.application_id,"producer_namespace":namespace,"fact_id":fact.id(),
        "metric":metric.as_str(),"owner_id":owner,"service_id":service_id,
        "evidence_revision":head.evidence_revision,
    });
    let prior = match session {
        Some(session) => prior.session(session).await?,
        None => prior.await?,
    }
    .ok_or(Error::Unavailable)?;
    if prior.status != head.status {
        return Err(Error::Unavailable);
    }
    Ok((head, prior))
}

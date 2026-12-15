use std::collections::BTreeMap;

use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{Bson, DateTime, Document, doc},
};

use crate::{
    models::{
        billing_tax_profile::BillingTaxProfile,
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        downstream_service::COLLECTION_NAME as SERVICES,
        sandbox_billing_settings::{COLLECTION_NAME as SETTINGS, SandboxBillingSettings},
        sandbox_rate_card::{COLLECTION_NAME as RATES, SandboxRateCard},
        sandbox_usage::{
            ProviderTarget,
            application::{Application, COLLECTION_NAME as APPLICATIONS},
            completeness::{COLLECTION_NAME as COMPLETENESS, StatementRecord},
            event::{COLLECTION_NAME as EVENTS, EventRecord},
            fact_head::{COLLECTION_NAME as FACT_HEADS, FactHead},
            policy_epoch::{COLLECTION_NAME as POLICY_EPOCHS, PolicyEpoch},
            stream::{COLLECTION_NAME as STREAMS, StreamRecord},
        },
        user::{COLLECTION_NAME as USERS, User},
    },
    services::billing::{
        BillingService, sandbox_rates,
        sandbox_runtime::{self, METRICS},
        sandbox_settings, taxes,
    },
};

use crate::services::billing::sandbox_usage::{
    Error,
    contract::{ParsedEvent, digest, text, valid_digest},
    facts::Fact,
    fingerprint,
    fleet::require_raw_financial_fleet,
    pricing, provider,
    statement::{self, Coverage, Dimension, Statement},
    validation::{OwnerResolution, account_subject, resolve_owner},
};

use super::prepaid::{PrepaidLimit, require_policy};

impl BillingService {
    pub(super) async fn prove_sandbox_fact(
        &self,
        db: &Database,
        row: &EventRecord,
        parsed: &ParsedEvent,
        fact: &Fact,
    ) -> Result<Proof, Error> {
        let owner = row.owner_id.as_deref().ok_or(Error::Unavailable)?;
        if !self.config.billing_enabled || self.config.billing_fail_closed {
            return Err(Error::Unavailable);
        }
        let service = sandbox_settings::resolve_service(db).await?;
        let event = &parsed.event;
        let proof_key = doc! {
            "producer_namespace":&event.producer_namespace, "sandbox_id":&event.sandbox_id,
            "source_epoch":&event.source_epoch, "basis":"allocated",
            "minute_start_ms":fact.start_ms.bson().div_euclid(60_000)*60_000,
            "status":"validated", "owner_id":owner,
        };
        let statement = db
            .collection::<StatementRecord>(COMPLETENESS)
            .find_one(proof_key.clone())
            .sort(doc! {"revision":-1})
            .await?
            .ok_or(Error::Unavailable)?;
        let coverage_digest = coverage_digest(db, proof_key, &statement, row, parsed, fact).await?;
        let epoch = db.collection::<PolicyEpoch>(POLICY_EPOCHS)
            .find_one(doc! {"account_ref":owner,"service_id":&service.id,
                "producer_namespace":&event.producer_namespace,"stream_fences.stream_id":&row.stream_id,"effective_at_ms":{"$lte":DateTime::now().timestamp_millis()}})
            .sort(doc! {"effective_at_ms":1})
            .await?.filter(valid_epoch).ok_or(Error::Unavailable)?;
        let prepaid = require_policy(db, &service.id, epoch.effective_at_ms, None).await?;
        let Some(fence) = epoch
            .stream_fences
            .iter()
            .find(|fence| fence.stream_id == row.stream_id)
        else {
            return Err(Error::Unavailable);
        };
        let start = fact.start_ms.bson().max(epoch.effective_at_ms);
        let shadow = row.sequence <= fence.sequence || start >= fact.end_ms.bson();
        let mut cards = BTreeMap::new();
        let mut pinned_target = None;
        if !shadow && fact.evidence_revision.0 == 1 {
            cards = cards_for_interval(db, start, fact.end_ms.bson(), None).await?;
        }
        if fact.evidence_revision.0 > 1 {
            for metric in METRICS {
                let head = db.collection::<FactHead>(FACT_HEADS).find_one(doc! {
                    "producer_namespace":&event.producer_namespace,"fact_id":fact.id(),"metric":metric.as_str(),
                }).await?.ok_or(Error::Unavailable)?;
                let previous = db
                    .collection::<Application>(APPLICATIONS)
                    .find_one(doc! {"_id":head.application_id})
                    .await?
                    .ok_or(Error::Unavailable)?;
                if let Some(target) = previous.target {
                    if pinned_target
                        .as_ref()
                        .is_some_and(|pinned| pinned != &target)
                    {
                        return Err(Error::Unavailable);
                    }
                    pinned_target = Some(target);
                }
                if previous.policy_epoch != epoch.policy_epoch {
                    return Err(Error::Unavailable);
                }
                for segment in previous.cumulative {
                    let card = db
                        .collection::<SandboxRateCard>(RATES)
                        .find_one(doc! {"_id":&segment.price.rate_card_id})
                        .await?
                        .ok_or(Error::Unavailable)?;
                    provider::verify_pin(&card, metric, &segment.price)?;
                    cards.insert(card.effective_from.timestamp_millis(), card);
                }
            }
        }
        let (target, taxes) = if cards.is_empty() {
            (None, None)
        } else {
            require_raw_financial_fleet(db).await?;
            let wallet = db
                .collection::<BillingWallet>(WALLETS)
                .find_one(doc! {"owner_id":owner})
                .await?
                .ok_or(Error::Unavailable)?;
            let (target, taxes) = if fact.evidence_revision.0 == 1 {
                let lago = self.lago.as_deref().ok_or(Error::Unavailable)?;
                let target = provider::target(&wallet, &self.config.lago_plan_code)?;
                let profile =
                    taxes::ensure_fresh(db, lago, &wallet, self.config.billing_rate_cache_ttl_secs)
                        .await?;
                let capture = taxes::begin_capture(db, &wallet).await?;
                (target, Some((capture, profile)))
            } else {
                let target = pinned_target.ok_or(Error::Unavailable)?;
                if provider::target(&wallet, &target.plan_code)? != target {
                    return Err(Error::Unavailable);
                }
                (target, None)
            };
            (Some(target), taxes)
        };
        let stream = db
            .collection::<StreamRecord>(STREAMS)
            .find_one(doc! {
                "_id":&row.stream_id, "validated":{"$gte":row.sequence},
            })
            .await?
            .ok_or(Error::Unavailable)?;
        Ok(Proof {
            service_id: service.id,
            producer_id: stream.producer_id,
            owner_id: owner.to_owned(),
            statement,
            coverage_digest,
            epoch,
            prepaid,
            target,
            cards,
            taxes,
            start,
        })
    }
}

pub(super) struct Proof {
    pub(super) service_id: String,
    pub(super) producer_id: String,
    pub(super) owner_id: String,
    pub(super) statement: StatementRecord,
    pub(super) coverage_digest: String,
    pub(super) epoch: PolicyEpoch,
    pub(super) prepaid: PrepaidLimit,
    pub(super) target: Option<ProviderTarget>,
    pub(super) cards: BTreeMap<i64, SandboxRateCard>,
    pub(super) taxes: Option<(taxes::TaxCapture, BillingTaxProfile)>,
    pub(super) start: i64,
}

pub(super) fn valid_epoch(epoch: &PolicyEpoch) -> bool {
    text(&epoch.policy_epoch)
        && epoch.effective_at_ms >= 0
        && epoch.effective_at_ms % 1000 == 0
        && !epoch.stream_fences.is_empty()
        && epoch
            .stream_fences
            .iter()
            .all(|f| f.sequence >= 0 && valid_digest(&f.digest))
        && epoch
            .stream_fences
            .iter()
            .map(|f| &f.stream_id)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == epoch.stream_fences.len()
}

async fn cards_for_interval(
    db: &Database,
    start: i64,
    end: i64,
    session: Option<&mut ClientSession>,
) -> Result<BTreeMap<i64, SandboxRateCard>, Error> {
    let rates = db.collection::<SandboxRateCard>(RATES);
    let first = rates
        .find_one(doc! {"effective_from":{"$lte":DateTime::from_millis(start)}})
        .sort(doc! {"effective_from":-1});
    let remainder = rates
        .find(doc! {
            "effective_from":{"$gt":DateTime::from_millis(start),"$lt":DateTime::from_millis(end)}
        })
        .limit(61);
    let (first, mut cards) = match session {
        Some(session) => {
            let first = first.session(&mut *session).await?;
            let mut cursor = remainder.session(&mut *session).await?;
            (first, cursor.stream(session).try_collect::<Vec<_>>().await?)
        }
        None => (
            first.await?,
            remainder.await?.try_collect::<Vec<_>>().await?,
        ),
    };
    if cards.len() >= 61 {
        return Err(Error::Unavailable);
    }
    cards.push(first.ok_or(Error::Unavailable)?);
    Ok(cards
        .into_iter()
        .map(|card| (card.effective_from.timestamp_millis(), card))
        .collect())
}

fn checked_statement(record: &StatementRecord) -> Result<Statement, Error> {
    if digest(&record.payload.bytes) != record.statement_digest {
        return Err(Error::Unavailable);
    }
    let statement = statement::parse(&record.payload.bytes)?;
    if statement.producer_hold.is_some() {
        return Err(Error::Unavailable);
    }
    Ok(statement)
}

async fn coverage_digest(
    db: &Database,
    mut key: Document,
    current: &StatementRecord,
    row: &EventRecord,
    parsed: &ParsedEvent,
    fact: &Fact,
) -> Result<String, Error> {
    let statement = checked_statement(current)?;
    if verify_coverage(&statement, row, parsed, fact).is_ok() {
        return Ok(current.statement_digest.clone());
    }
    // The latest statement can replace an unapplied fact with a correction.
    // Require that exact validated successor and the predecessor's own proof.
    let replacement = statement
        .facts
        .iter()
        .find(|reference| {
            reference.fact_id == fact.id()
                && reference.evidence_revision > fact.evidence_revision
                && reference.stream_id == row.stream_id
        })
        .ok_or(Error::Unavailable)?;
    let successor = db
        .collection::<EventRecord>(EVENTS)
        .find_one(doc! {
            "stream_id":&row.stream_id,"event_id":&replacement.event_id,
            "sequence":{"$gt":row.sequence},"validation_status":"validated",
            "payload_digest":&replacement.event_digest,"owner_id":&row.owner_id,
        })
        .await?
        .ok_or(Error::Unavailable)?;
    let corrected =
        crate::services::billing::sandbox_usage::contract::parse_event(&successor.payload.bytes)?;
    let corrected_fact = corrected
        .facts
        .iter()
        .find(|candidate| {
            candidate.id() == fact.id()
                && candidate.evidence_revision == replacement.evidence_revision
        })
        .ok_or(Error::Unavailable)?;
    if digest(&successor.payload.bytes) != successor.payload_digest
        || !corrected.is_correction()
        || corrected.event.source_digest != parsed.event.source_digest
    {
        return Err(Error::Unavailable);
    }
    verify_coverage(&statement, &successor, &corrected, corrected_fact)?;
    for metric in METRICS {
        if pricing::source_keys(&parsed.event, fact, metric)?
            != pricing::source_keys(&corrected.event, corrected_fact, metric)?
        {
            return Err(Error::Unavailable);
        }
    }
    key.insert("status", "superseded");
    key.insert("covered_events", &row.payload_digest);
    key.insert("revision", doc! {"$lt":current.revision});
    let previous = db
        .collection::<StatementRecord>(COMPLETENESS)
        .find_one(key)
        .sort(doc! {"revision":-1})
        .await?
        .ok_or(Error::Unavailable)?;
    verify_coverage(&checked_statement(&previous)?, row, parsed, fact)?;
    Ok(previous.statement_digest)
}

fn verify_coverage(
    statement: &Statement,
    row: &EventRecord,
    parsed: &ParsedEvent,
    fact: &Fact,
) -> Result<(), Error> {
    if !statement.facts.iter().any(|reference| {
        reference.fact_id == fact.id()
            && reference.evidence_revision == fact.evidence_revision
            && reference.event_digest == row.payload_digest
            && reference.stream_id == row.stream_id
            && reference.event_id == row.event_id
    }) || statement.owner != parsed.event.owner_ref
    {
        return Err(Error::Unavailable);
    }
    require_metric_coverage(statement, fact)
}

fn require_metric_coverage(statement: &Statement, fact: &Fact) -> Result<(), Error> {
    let quantities = fact.allocated.ok_or(Error::Unavailable)?;
    for (dimension, quantity) in [Dimension::Cpu, Dimension::Memory, Dimension::Disk]
        .into_iter()
        .zip(quantities)
    {
        if quantity > 0
            && !statement.contributions.iter().any(|c| {
                c.dimension == dimension
                    && c.interval.start_ms == fact.start_ms
                    && c.interval.end_ms == fact.end_ms
                    && c.coverage == Coverage::Observed
                    && c.facts.iter().any(|id| id == fact.id())
            })
        {
            return Err(Error::Unavailable);
        }
    }
    Ok(())
}

pub(super) async fn revalidate_proof(
    db: &Database,
    session: &mut ClientSession,
    row: &EventRecord,
    parsed: &ParsedEvent,
    proof: &Proof,
    fact: &Fact,
    issuer: &str,
) -> Result<User, Error> {
    let catalog = db
        .collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&proof.service_id,"slug":sandbox_settings::CMA_SLUG,"is_active":true},
            doc! {"$inc":{"sandbox_billing_revision":1_i64}},
        )
        .session(&mut *session)
        .await?;
    let stream = db.collection::<StreamRecord>(STREAMS).find_one(doc! {
        "_id":&row.stream_id, "validated":{"$gte":row.sequence}, "producer_id":&proof.producer_id,
        "producer_namespace":&parsed.event.producer_namespace, "sandbox_id":&parsed.event.sandbox_id,
        "source_epoch":&parsed.event.source_epoch, "basis":"allocated",
    }).session(&mut *session).await?.ok_or(Error::Unavailable)?;
    let producer = db
        .collection::<SandboxBillingSettings>(SETTINGS)
        .find_one(doc! {
            "_id":&proof.service_id,"authorized_producer_service_account_id":&stream.producer_id,
        })
        .session(&mut *session)
        .await?
        .ok_or(Error::Unavailable)?;
    let changed = db.collection::<Document>(SETTINGS).update_one(
        doc! {"_id":&proof.service_id,"revision":producer.revision,"authorized_producer_service_account_id":&stream.producer_id},
        doc! {"$inc":{"admission_revision":1_i64}},
    ).session(&mut *session).await?;
    if catalog.matched_count != 1
        || changed.matched_count != 1
        || resolve_owner(db, session, issuer, &parsed.event.owner_ref).await?
            != OwnerResolution::Resolved
        || account_subject(&parsed.event.owner_ref) != proof.owner_id
    {
        return Err(Error::Unavailable);
    }
    // Custody fenced the originating token. Settlement fences the same
    // producer account's live authority so routine token expiry does not
    // invalidate already authenticated usage.
    sandbox_runtime::fence_producer_account(
        db,
        session,
        &stream.producer_id,
        crate::services::billing::sandbox_usage::WRITE_SCOPE,
        None,
    )
    .await?;
    let owner = db
        .collection::<User>(USERS)
        .find_one_and_update(
            doc! {"_id":&proof.owner_id,"is_active":true,"deletion_requested_at":Bson::Null},
            doc! {"$inc":{"sandbox_billing_revision":1_i64}},
        )
        .session(&mut *session)
        .await?
        .ok_or(Error::Unavailable)?;

    let epoch = db.collection::<PolicyEpoch>(POLICY_EPOCHS).find_one(doc! {
        "account_ref":&proof.epoch.account_ref,"service_id":&proof.service_id,"policy_epoch":&proof.epoch.policy_epoch,
    }).session(&mut *session).await?.ok_or(Error::Unavailable)?;
    if epoch != proof.epoch
        || require_policy(db, &proof.service_id, epoch.effective_at_ms, Some(session)).await?
            != proof.prepaid
    {
        return Err(Error::Unavailable);
    }
    let fence = epoch
        .stream_fences
        .iter()
        .find(|fence| fence.stream_id == row.stream_id)
        .ok_or(Error::Unavailable)?;
    if fence.sequence > 0 && db.collection::<Document>(EVENTS).find_one(doc! {
        "stream_id":&row.stream_id,"sequence":fence.sequence,"payload_digest":&fence.digest,"validation_status":"validated",
    }).projection(doc! {"_id":1}).session(&mut *session).await?.is_none() {
        return Err(Error::Unavailable);
    }

    let current_statement = db.collection::<Document>(COMPLETENESS).update_one(
        doc! {"_id":&proof.statement.receipt_id,"statement_digest":&proof.statement.statement_digest,"status":"validated"},
        doc! {"$inc":{"application_fence":1_i64}},
    ).session(&mut *session).await?;
    if current_statement.matched_count != 1 {
        return Err(Error::Unavailable);
    }
    if !proof.cards.is_empty() {
        sandbox_rates::fence(db, session).await?;
        if fact.evidence_revision.0 == 1 {
            let live_cards =
                cards_for_interval(db, proof.start, fact.end_ms.bson(), Some(session)).await?;
            if !live_cards
                .values()
                .map(|card| &card.id)
                .eq(proof.cards.values().map(|card| &card.id))
            {
                return Err(Error::Unavailable);
            }
        }
        for card in proof.cards.values() {
            let live = db
                .collection::<SandboxRateCard>(RATES)
                .find_one(doc! {"_id":&card.id,"version":card.version,"sync_status":"synced"})
                .session(&mut *session)
                .await?
                .ok_or(Error::Unavailable)?;
            if live.effective_from != card.effective_from
                || live.plan_code != card.plan_code
                || fingerprint(&live.prices).map_err(|_| Error::Invalid)?
                    != fingerprint(&card.prices).map_err(|_| Error::Invalid)?
            {
                return Err(Error::Unavailable);
            }
        }
    }
    if let Some((capture, profile)) = &proof.taxes
        && !taxes::fence_published_in_session(db, session, capture, profile).await?
    {
        return Err(Error::Unavailable);
    }
    Ok(owner)
}

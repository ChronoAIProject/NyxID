//! Verify durable source positions and coverage independently of application.
use std::collections::BTreeMap;

use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};

use crate::models::sandbox_usage::{
    EventRecord, StatementRecord, StatementStatus, StreamRecord, ValidationStatus,
    completeness::COLLECTION_NAME as COMPLETENESS, event::COLLECTION_NAME as EVENTS,
    stream::COLLECTION_NAME as STREAMS,
};

use super::{
    Error, completeness,
    contract::{Basis, ParsedEvent, digest, parse_event},
    durable_transaction,
    facts::{Fact, MeasuredCoverage, Quality},
    fingerprint, finish,
    statement::{self, Contribution, Coverage, Dimension, Position, Statement},
    validation::{OwnerResolution, account_subject, resolve_owner},
};

const RETRY_MS: i64 = 5_000;
const MAX_RETRY_MS: i64 = 300_000;

/// A statement waits for events that may arrive much later. The longer it has
/// waited, the less often it is checked.
fn retry_at(accepted: DateTime, now: DateTime) -> DateTime {
    let now = now.timestamp_millis();
    let waited = now.saturating_sub(accepted.timestamp_millis());
    DateTime::from_millis(now + (waited / 10).clamp(RETRY_MS, MAX_RETRY_MS))
}

pub(super) async fn advance(db: &Database, issuer: &str) -> Result<bool, Error> {
    let mut session = durable_transaction(db).await?;
    let result = advance_in_session(db, &mut session, issuer).await;
    finish(&mut session, result).await
}

async fn advance_in_session(
    db: &Database,
    session: &mut ClientSession,
    issuer: &str,
) -> Result<bool, Error> {
    let statements = db.collection::<StatementRecord>(COMPLETENESS);
    let now = super::now();
    let Some(mut row) = statements
        .find_one(doc! {"status":"pending","next_attempt_at":{"$lte":now}})
        .sort(doc! {"next_attempt_at":1,"_id":1})
        .session(&mut *session)
        .await?
    else {
        return Ok(false);
    };
    let statement = statement::parse(&row.payload.bytes).map_err(|_| Error::Unavailable)?;
    if digest(&row.payload.bytes) != row.statement_digest
        || statement.statement_id != row.statement_id
        || statement.revision.bson() != row.revision
    {
        return Err(Error::Unavailable);
    }

    let predecessor = if row.revision > 1 {
        let mut key = completeness::head(&statement);
        key.insert("revision", row.revision - 1);
        statements.find_one(key).session(&mut *session).await?
    } else {
        None
    };

    let status = match (row.revision, predecessor.as_ref()) {
        (2.., None) => StatementStatus::Pending,
        (_, Some(prior))
            if Some(prior.statement_digest.as_str())
                != statement.previous_statement_digest.as_deref()
                || prior.producer_id != row.producer_id
                || prior.status == StatementStatus::Rejected =>
        {
            StatementStatus::Rejected
        }
        (_, Some(prior)) if prior.status != StatementStatus::Validated => StatementStatus::Pending,
        _ => check_evidence(db, session, issuer, &row, &statement).await?,
    };
    row.status = status;
    row.next_attempt_at = retry_at(row.accepted_at, now);
    if status == StatementStatus::Validated {
        row.owner_id = Some(account_subject(&statement.owner).into_owned());
        if let Some(prior) = predecessor {
            let superseded = statements
                .update_one(
                    doc! {"_id":prior.receipt_id,"status":"validated"},
                    doc! {"$set":{"status":"superseded"}},
                )
                .session(&mut *session)
                .await?;
            if superseded.modified_count != 1 {
                return Err(Error::Unavailable);
            }
        }
    }
    statements
        .replace_one(doc! {"_id":&row.receipt_id}, &row)
        .session(session)
        .await?;
    Ok(true)
}

async fn check_evidence(
    db: &Database,
    session: &mut ClientSession,
    issuer: &str,
    row: &StatementRecord,
    statement: &Statement,
) -> Result<StatementStatus, Error> {
    match resolve_owner(db, session, issuer, &statement.owner).await? {
        OwnerResolution::Rejected => return Ok(StatementStatus::Rejected),
        OwnerResolution::Unresolved => return Ok(StatementStatus::Pending),
        OwnerResolution::Resolved => {}
    }
    let owner = fingerprint(&statement.owner)?;
    for position in &statement.positions {
        let status = check_position(db, session, row, position, &owner).await?;
        if status != StatementStatus::Validated {
            return Ok(status);
        }
    }
    let allocated = &statement.positions[0];
    let sources = db.collection::<Document>(EVENTS);
    for slice in &statement.timeline {
        let source = sources
            .find_one(doc! {
                "stream_id":&allocated.stream_id,
                "source_revisions":slice.source_revision.bson(),
                "source_digest":&slice.source_digest,
                "sequence":{"$lte":allocated.sequence.bson()},
                "validation_status":"validated",
            })
            .projection(doc! {"_id":1})
            .session(&mut *session)
            .await?;
        if source.is_none() {
            return Ok(StatementStatus::Pending);
        }
    }

    let events = db.collection::<EventRecord>(EVENTS);
    let mut references = BTreeMap::<&str, (String, ParsedEvent)>::new();
    let mut facts = BTreeMap::<&str, (&Fact, &ParsedEvent)>::new();
    let position = statement.positions.last().ok_or(Error::Invalid)?;
    for reference in &statement.facts {
        if references.contains_key(reference.event_id.as_str()) {
            continue;
        }
        let Some(event) = events
            .find_one(doc! {
                "producer_namespace":&statement.producer_namespace,
                "event_id":&reference.event_id,
            })
            .session(&mut *session)
            .await?
        else {
            return Ok(StatementStatus::Pending);
        };
        if event.payload_digest != reference.event_digest
            || digest(&event.payload.bytes) != event.payload_digest
            || event.stream_id != reference.stream_id
            || event.sequence > position.sequence.bson()
            || event.validation_status == ValidationStatus::Rejected
        {
            return Ok(StatementStatus::Rejected);
        }
        if event.validation_status != ValidationStatus::Validated {
            return Ok(StatementStatus::Pending);
        }
        let parsed = parse_event(&event.payload.bytes).map_err(|_| Error::Unavailable)?;
        references.insert(&reference.event_id, (event.payload_digest, parsed));
    }

    for reference in &statement.facts {
        let (stored_digest, parsed) = references
            .get(reference.event_id.as_str())
            .ok_or(Error::Unavailable)?;
        if stored_digest != &reference.event_digest {
            return Ok(StatementStatus::Rejected);
        }
        let Some(fact) = parsed
            .facts
            .iter()
            .find(|fact| fact.id() == reference.fact_id)
        else {
            return Ok(StatementStatus::Pending);
        };
        if fact.evidence_revision != reference.evidence_revision
            || fact.start_ms >= statement.scope.end_ms
            || fact.end_ms <= statement.scope.start_ms
        {
            return Ok(StatementStatus::Rejected);
        }
        facts.insert(fact.id(), (fact, parsed));
    }
    if contributions_match(statement, &facts)? {
        Ok(StatementStatus::Validated)
    } else {
        Ok(StatementStatus::Rejected)
    }
}

fn contributions_match(
    statement: &Statement,
    facts: &BTreeMap<&str, (&Fact, &ParsedEvent)>,
) -> Result<bool, Error> {
    let mut measured_extents = BTreeMap::<(&str, Dimension), u64>::new();
    for contribution in &statement.contributions {
        for id in &contribution.facts {
            let Some((fact, evidence)) = facts.get(id.as_str()) else {
                return Ok(false);
            };
            if !matches_binding(fact, contribution) {
                return Ok(false);
            }
            if statement.basis == Basis::Allocated {
                let matches_source = statement.timeline.iter().any(|slice| {
                    slice.interval == contribution.interval
                        && slice.source_digest == evidence.event.source_digest
                        && evidence.event.source_refs.iter().any(|reference| {
                            reference.revision == slice.source_revision
                                && contribution.binding_revisions.contains(&reference.revision)
                        })
                });
                if !matches_source || !matches_allocated_coverage(fact, contribution) {
                    return Ok(false);
                }
            } else {
                let Some(measured) = fact.measured else {
                    return Ok(false);
                };
                if measured_label(measured[dimension_index(contribution.dimension)])
                    != contribution.coverage
                {
                    return Ok(false);
                }
                let extent = &contribution.interval;
                let duration = extent
                    .end_ms
                    .0
                    .checked_sub(extent.start_ms.0)
                    .ok_or(Error::Invalid)?;
                let total = measured_extents
                    .entry((fact.id(), contribution.dimension))
                    .or_default();
                *total = total.checked_add(duration).ok_or(Error::Invalid)?;
            }
        }
    }
    if statement.basis == Basis::Measured {
        for (fact, _) in facts.values() {
            let Some(measured) = fact.measured else {
                return Ok(false);
            };
            for (dimension, metric) in [Dimension::Cpu, Dimension::Memory, Dimension::Disk]
                .into_iter()
                .zip(measured)
            {
                let proved_ms = measured_extents
                    .get(&(fact.id(), dimension))
                    .copied()
                    .unwrap_or(0);
                if proved_ms != metric.expected_binding_ms.0 {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn dimension_index(dimension: Dimension) -> usize {
    match dimension {
        Dimension::Cpu => 0,
        Dimension::Memory => 1,
        Dimension::Disk => 2,
    }
}

fn measured_label(metric: MeasuredCoverage) -> Coverage {
    match metric.quality {
        Quality::Observed if metric.quantity.is_some_and(|quantity| quantity.0 == 0) => {
            Coverage::ObservedZero
        }
        Quality::Observed => Coverage::Observed,
        Quality::Partial => Coverage::Partial,
        Quality::Missing => Coverage::Missing,
        Quality::Estimated => Coverage::Estimated,
    }
}

async fn check_position(
    db: &Database,
    session: &mut ClientSession,
    row: &StatementRecord,
    position: &Position,
    owner: &str,
) -> Result<StatementStatus, Error> {
    let Some(stream) = db
        .collection::<StreamRecord>(STREAMS)
        .find_one(doc! {"_id":&position.stream_id})
        .session(&mut *session)
        .await?
    else {
        return Ok(StatementStatus::Pending);
    };
    if stream.producer_namespace != row.producer_namespace
        || stream.producer_id != row.producer_id
        || stream.sandbox_id != row.sandbox_id
        || stream.source_epoch != row.source_epoch
        || stream.owner_fingerprint != owner
        || stream.basis != position.basis.as_str()
    {
        return Ok(StatementStatus::Rejected);
    }
    let event = db
        .collection::<EventRecord>(EVENTS)
        .find_one(doc! {"stream_id":&position.stream_id,"sequence":position.sequence.bson()})
        .session(session)
        .await?;
    Ok(match event {
        Some(event)
            if event.payload_digest != position.digest
                || event.validation_status == ValidationStatus::Rejected =>
        {
            StatementStatus::Rejected
        }
        Some(event)
            if stream.validated >= position.sequence.bson()
                && event.validation_status == ValidationStatus::Validated =>
        {
            StatementStatus::Validated
        }
        _ => StatementStatus::Pending,
    })
}

fn matches_binding(fact: &Fact, contribution: &Contribution) -> bool {
    if fact.start_ms > contribution.interval.start_ms || fact.end_ms < contribution.interval.end_ms
    {
        return false;
    }
    let expected = &contribution.resource;
    match contribution.dimension {
        Dimension::Disk => {
            fact.resource.home_id.as_deref() == Some(expected.id.as_str())
                && fact.resource.home_generation.as_deref() == Some(expected.generation.as_str())
        }
        Dimension::Cpu | Dimension::Memory => {
            fact.resource.runtime_id.as_deref() == Some(expected.id.as_str())
                && fact
                    .resource
                    .runtime_generation
                    .is_some_and(|n| n.0.to_string() == expected.generation)
        }
    }
}

fn matches_allocated_coverage(fact: &Fact, contribution: &Contribution) -> bool {
    let Some(allocated) = fact.allocated else {
        return false;
    };
    let quantity = allocated[dimension_index(contribution.dimension)];
    match contribution.coverage {
        Coverage::Observed => true,
        Coverage::ObservedZero => quantity == 0,
        Coverage::Missing | Coverage::Estimated | Coverage::Partial | Coverage::Unresolved => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::billing::sandbox_usage::contract::{MeasuredQuantity, Number};

    #[test]
    fn measured_zero_and_missing_usage_have_distinct_coverage() {
        let measured = MeasuredCoverage {
            quality: Quality::Observed,
            quantity: Some(MeasuredQuantity(0)),
            expected_binding_ms: Number(60_000),
        };
        assert_eq!(measured_label(measured), Coverage::ObservedZero);
        assert_eq!(
            measured_label(MeasuredCoverage {
                quantity: Some(MeasuredQuantity(1)),
                ..measured
            }),
            Coverage::Observed
        );
        assert_eq!(
            measured_label(MeasuredCoverage {
                quality: Quality::Missing,
                quantity: None,
                ..measured
            }),
            Coverage::Missing
        );
    }

    #[test]
    fn a_waiting_statement_is_checked_less_often_over_time() {
        let accepted = 1_000_000;
        for (waited, delay) in [
            (-1_000, 5_000),
            (0, 5_000),
            (50_000, 5_000),
            (600_000, 60_000),
            (3_000_000, 300_000),
            (172_800_000, 300_000),
        ] {
            let now = accepted + waited;
            let next = retry_at(DateTime::from_millis(accepted), DateTime::from_millis(now));
            assert_eq!(next.timestamp_millis(), now + delay, "after {waited} ms");
        }
    }
}

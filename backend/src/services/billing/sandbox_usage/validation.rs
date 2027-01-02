//! Advance the validated chain independently of financial settlement.
use crate::services::job_health::mongo::DbJob;
use std::time::Duration;

use mongodb::{
    ClientSession, Collection, Database,
    bson::{Bson, DateTime, doc},
};
use serde::Deserialize;

use crate::{
    config::AppConfig,
    models::{
        sandbox_usage::{
            FinancialStatus, OwnerStatus, ValidationReason, ValidationStatus,
            event::{COLLECTION_NAME as EVENTS, EventRecord},
            stream::{COLLECTION_NAME as STREAMS, StreamRecord},
        },
        user::{COLLECTION_NAME as USERS, UserType},
    },
    services::{shutdown, transaction_service::durable_database},
};

use super::{
    Error,
    contract::{Basis, Owner, OwnerKind, ParsedEvent, digest, parse_event, uuid},
    durable_transaction, fingerprint, finish,
};

const PASS_LIMIT: usize = 32;
const RETRY_MS: i64 = 5_000;

pub(crate) fn spawn(db: &Database, config: &AppConfig) -> Option<tokio::task::JoinHandle<()>> {
    if !config.sandbox_usage.ingest {
        return None;
    }
    let db = durable_database(db);
    let issuer = config.jwt_issuer.clone();
    Some(
        shutdown::process().spawn_recurring(DbJob::SandboxValidation, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            while let Some(_work) = shutdown::process().tick(&mut interval).await {
                for _ in 0..PASS_LIMIT {
                    match process(&db, &issuer).await {
                        Ok(true) => {}
                        Ok(false) => break,
                        // Every server takes the oldest item. The one that loses
                        // leaves it to the other and looks again on its next tick.
                        Err(error) if error.is_write_conflict() => break,
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                "Sandbox usage validation will retry after a storage or state error"
                            );
                            break;
                        }
                    }
                }
            }
        }),
    )
}

pub(in crate::services::billing) async fn process(
    db: &Database,
    issuer: &str,
) -> Result<bool, Error> {
    let chain_work = advance(db, issuer).await?;
    let statement_work = super::completeness_validation::advance(db, issuer).await?;
    Ok(chain_work || statement_work)
}

async fn advance(db: &Database, issuer: &str) -> Result<bool, Error> {
    let mut session = durable_transaction(db).await?;
    let result = advance_in_session(db, &mut session, issuer).await;
    finish(&mut session, result).await
}

async fn advance_in_session(
    db: &Database,
    session: &mut ClientSession,
    issuer: &str,
) -> Result<bool, Error> {
    let streams = db.collection::<StreamRecord>(STREAMS);
    let now = super::now();
    let Some(mut stream) = streams
        .find_one(doc! {"validation_due":true,"next_attempt_at":{"$lte":now}})
        .sort(doc! {"next_attempt_at":1,"_id":1})
        .session(&mut *session)
        .await?
    else {
        return Ok(false);
    };
    let Some(sequence) = stream
        .validated
        .checked_add(1)
        .filter(|&sequence| sequence <= stream.custody)
    else {
        return defer_stream(
            &streams,
            session,
            &stream,
            now,
            "Sandbox usage validation cannot advance beyond custody",
        )
        .await;
    };
    let events = db.collection::<EventRecord>(EVENTS);
    let Some(mut next) = events
        .find_one(doc! {"stream_id":&stream.stream_id,"sequence":sequence})
        .session(&mut *session)
        .await?
    else {
        return defer_stream(
            &streams,
            session,
            &stream,
            now,
            "Sandbox usage validation is missing the next event",
        )
        .await;
    };
    let Ok(parsed) = parse_event(&next.payload.bytes) else {
        return defer_stream(
            &streams,
            session,
            &stream,
            now,
            "Sandbox usage validation cannot read the next event payload",
        )
        .await;
    };
    // Settlement selects the policy in force at its own clock. An event dated
    // slightly ahead therefore waits until this clock has reached it.
    let produced_at = parsed.event.produced_at_ms.bson();
    if produced_at > now.timestamp_millis() {
        return postpone(
            &streams,
            session,
            &stream,
            DateTime::from_millis(produced_at),
        )
        .await;
    }
    let source_reason = if parsed.is_correction() {
        match prior_source_proof(db, session, &stream, &parsed).await {
            Err(Error::Unavailable) => {
                return defer_stream(
                    &streams,
                    session,
                    &stream,
                    now,
                    "Sandbox usage validation cannot read prior source evidence",
                )
                .await;
            }
            result => result?,
        }
    } else if stream.validated > 0 {
        let Some(row) = events
            .find_one(doc! {"stream_id":&stream.stream_id,"sequence":{"$lte":stream.validated},"correction":false})
            .sort(doc! {"sequence":-1})
            .session(&mut *session)
            .await?
        else {
            return defer_stream(
                &streams, session, &stream, now,
                "Sandbox usage validation is missing prior source evidence",
            )
            .await;
        };
        let Ok(prior) = parse_event(&row.payload.bytes) else {
            return defer_stream(
                &streams,
                session,
                &stream,
                now,
                "Sandbox usage validation cannot read prior source evidence",
            )
            .await;
        };
        source_error(&prior, &parsed)
    } else {
        None
    };
    let event = &parsed.event;
    let reason = if digest(&next.payload.bytes) != next.payload_digest
        || event.sequence.bson() != sequence
        || event.event_id != next.event_id
        || event.stream_id != stream.stream_id
        || event.producer_namespace != stream.producer_namespace
        || event.sandbox_id != stream.sandbox_id
        || event.source_epoch != stream.source_epoch
        || event.basis.as_str() != stream.basis
        || fingerprint(&event.owner_ref).map_err(|_| Error::Invalid)? != stream.owner_fingerprint
        || next.correction != parsed.is_correction()
        || event.previous_event_digest != stream.validated_digest
    {
        Some(ValidationReason::InvalidEvidence)
    } else {
        source_reason
    };

    let owner = resolve_owner(db, session, issuer, &event.owner_ref).await?;
    next.owner_status = match owner {
        OwnerResolution::Resolved => OwnerStatus::Resolved,
        OwnerResolution::Unresolved => OwnerStatus::Unresolved,
        OwnerResolution::Rejected => OwnerStatus::Rejected,
    };
    next.owner_id = (owner == OwnerResolution::Resolved)
        .then(|| account_subject(&event.owner_ref).into_owned());
    next.validation_reason = reason;
    let mut stream_filter = doc! {"_id": &stream.stream_id, "revision": stream.revision};
    let mut stream_fields = doc! {};
    if reason.is_some() || owner == OwnerResolution::Rejected {
        next.validation_status = if reason == Some(ValidationReason::SourceGap) {
            ValidationStatus::Pending
        } else {
            ValidationStatus::Rejected
        };
        if next.financial_status != FinancialStatus::Shadow {
            next.financial_status = FinancialStatus::Held;
        }
    } else if let Some(owner_id) = &next.owner_id {
        if stream
            .owner_id
            .as_ref()
            .is_some_and(|bound| bound != owner_id)
        {
            return defer_stream(
                &streams,
                session,
                &stream,
                now,
                "Sandbox usage validation found a conflicting stream owner binding",
            )
            .await;
        }
        let Some(revision) = stream.revision.checked_add(1) else {
            return defer_stream(
                &streams,
                session,
                &stream,
                now,
                "Sandbox usage validation cannot advance the stream revision",
            )
            .await;
        };
        stream_filter.insert(
            "$or",
            vec![doc! {"owner_id": null}, doc! {"owner_id": owner_id}],
        );
        stream_fields.insert("owner_id", owner_id);
        next.validation_status = ValidationStatus::Validated;
        stream.validated = sequence;
        stream.validated_digest = Some(next.payload_digest.clone());
        stream.revision = revision;
    }
    stream.validation_due =
        stream.validated < stream.custody && next.validation_status != ValidationStatus::Rejected;
    // Give other streams a turn whenever this head needs external repair.
    stream.next_attempt_at = if sequence == stream.validated {
        now
    } else {
        retry_at(now)
    };
    next.next_attempt_at = stream.next_attempt_at;
    stream_fields.insert("validated", stream.validated);
    stream_fields.insert("validated_digest", stream.validated_digest.as_deref());
    stream_fields.insert("revision", stream.revision);
    stream_fields.insert("validation_due", stream.validation_due);
    stream_fields.insert("next_attempt_at", stream.next_attempt_at);

    events
        .replace_one(doc! {"_id":&next.receipt_id}, &next)
        .session(&mut *session)
        .await?;
    let outcome = streams
        .update_one(stream_filter, doc! {"$set": stream_fields})
        .session(&mut *session)
        .await?;
    if outcome.matched_count != 1 {
        return Err(Error::Unavailable);
    }
    Ok(true)
}

async fn defer_stream(
    streams: &Collection<StreamRecord>,
    session: &mut ClientSession,
    stream: &StreamRecord,
    now: DateTime,
    reason: &'static str,
) -> Result<bool, Error> {
    tracing::warn!("{reason}");
    postpone(streams, session, stream, retry_at(now)).await
}

async fn postpone(
    streams: &Collection<StreamRecord>,
    session: &mut ClientSession,
    stream: &StreamRecord,
    until: DateTime,
) -> Result<bool, Error> {
    let outcome = streams
        .update_one(
            doc! {"_id": &stream.stream_id, "revision": stream.revision},
            doc! {"$set": {"next_attempt_at": until}},
        )
        .session(session)
        .await?;
    Ok(outcome.matched_count == 1)
}

fn retry_at(now: DateTime) -> DateTime {
    DateTime::from_millis(now.timestamp_millis() + RETRY_MS)
}

fn source_error(prior: &ParsedEvent, next: &ParsedEvent) -> Option<ValidationReason> {
    if next.event.basis != Basis::Allocated {
        return None;
    }
    let previous = prior
        .event
        .source_refs
        .iter()
        .max_by_key(|s| (s.revision, s.part))?;
    let current = next
        .event
        .source_refs
        .iter()
        .min_by_key(|s| (s.revision, s.part))?;
    if current.revision > previous.revision {
        return (previous.revision.0.checked_add(1) != Some(current.revision.0)
            || current.part.0 != 0)
            .then_some(ValidationReason::SourceGap);
    }
    if current.revision < previous.revision
        || current.id != previous.id
        || next.event.source_digest != prior.event.source_digest
    {
        return Some(ValidationReason::InvalidEvidence);
    }
    // An opening and its first usage part describe the same source capture.
    if prior.event.sequence.0 == 1 && previous.part == current.part {
        return None;
    }
    (previous.part.0.checked_add(1) != Some(current.part.0)).then_some(ValidationReason::SourceGap)
}

async fn prior_source_proof(
    db: &Database,
    session: &mut ClientSession,
    stream: &StreamRecord,
    correction: &ParsedEvent,
) -> Result<Option<ValidationReason>, Error> {
    let event = &correction.event;
    let events = db.collection::<EventRecord>(EVENTS);
    for reference in &event.source_refs {
        let Some(prior) = events
            .find_one(doc! {
                "stream_id":&stream.stream_id,"sequence":{"$lte":stream.validated},
                "source_revisions":reference.revision.bson(),"source_digest":&event.source_digest,
                "correction":false,"validation_status":"validated",
            })
            .sort(doc! {"sequence":1})
            .session(&mut *session)
            .await?
        else {
            return Ok(Some(ValidationReason::SourceGap));
        };
        let prior = parse_event(&prior.payload.bytes).map_err(|_| Error::Unavailable)?;
        // An opening's first source also proves the revision, so later parts
        // are checked against the original immutable application head.
        if !prior.event.source_refs.iter().any(|first| {
            first.kind == reference.kind
                && first.id == reference.id
                && first.revision == reference.revision
        }) {
            return Ok(Some(ValidationReason::InvalidEvidence));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum OwnerResolution {
    Resolved,
    Unresolved,
    Rejected,
}

#[derive(Deserialize)]
struct OwnerAccount {
    #[serde(default)]
    user_type: UserType,
}

pub(super) fn account_subject(owner: &Owner) -> std::borrow::Cow<'_, str> {
    #[cfg(test)]
    if let Ok(Some(account)) = super::golden_tests::OWNER_MAPPING.try_with(|mapping| {
        mapping
            .borrow()
            .as_ref()
            .filter(|(input, _)| {
                input.issuer == owner.issuer
                    && input.subject == owner.subject
                    && (input.kind == owner.kind || owner.kind == OwnerKind::Unresolved)
            })
            .map(|(_, account)| account.clone())
    }) {
        return account.into();
    }
    owner.subject.as_str().into()
}

pub(super) async fn resolve_owner(
    db: &Database,
    session: &mut ClientSession,
    issuer: &str,
    owner: &Owner,
) -> Result<OwnerResolution, Error> {
    if owner.issuer != issuer {
        return Ok(OwnerResolution::Rejected);
    }
    let subject = account_subject(owner);
    if !uuid(&subject) {
        return Ok(OwnerResolution::Unresolved);
    }
    let account = db
        .collection::<OwnerAccount>(USERS)
        .find_one(doc! {"_id":&*subject,"is_active":true,"deletion_requested_at":Bson::Null})
        .projection(doc! {"_id":0,"user_type":1})
        .session(session)
        .await?;
    Ok(match account {
        None => OwnerResolution::Unresolved,
        Some(row)
            if matches!(
                (owner.kind, row.user_type),
                (OwnerKind::Unresolved, _)
                    | (OwnerKind::User, UserType::Person)
                    | (OwnerKind::Organization, UserType::Org)
            ) =>
        {
            OwnerResolution::Resolved
        }
        Some(_) => OwnerResolution::Rejected,
    })
}

use mongodb::{
    ClientSession, Database,
    bson::{DateTime, doc},
};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    models::sandbox_usage::{
        FinancialStatus, OwnerStatus, ValidationReason, ValidationStatus,
        event::{COLLECTION_NAME as EVENTS, EventRecord},
        stream::{COLLECTION_NAME as STREAMS, StreamRecord},
    },
    services::transaction_service::durable_database,
};

use super::{
    Error, Producer, binary,
    contract::{Basis, Number, ParsedEvent, digest, parse_event, uuid},
    fingerprint, sandbox_runtime,
};

/// How far a producer's clock may run ahead. It also covers a time that was
/// rounded up to the next full second.
pub(crate) const CLOCK_TOLERANCE_MS: i64 = 5_000;

#[derive(Serialize)]
pub(crate) struct Receipt {
    receipt_id: String,
    event_id: String,
    stream_id: String,
    sequence: Number,
    payload_digest: String,
    accepted_at_ms: Number,
    custody: &'static str,
}

#[derive(Serialize)]
pub(crate) struct Processing {
    validation_status: ValidationStatus,
    validation_reason: Option<ValidationReason>,
    owner_status: OwnerStatus,
    financial_status: FinancialStatus,
}

#[derive(Serialize)]
pub(crate) struct ReceiptResponse {
    receipt: Receipt,
    processing: Processing,
}

impl TryFrom<EventRecord> for ReceiptResponse {
    type Error = Error;
    fn try_from(row: EventRecord) -> Result<Self, Error> {
        Ok(Self {
            receipt: Receipt {
                receipt_id: row.receipt_id,
                event_id: row.event_id,
                stream_id: row.stream_id,
                sequence: Number(row.sequence.try_into().map_err(|_| Error::Unavailable)?),
                payload_digest: row.payload_digest,
                accepted_at_ms: Number(
                    row.accepted_at
                        .timestamp_millis()
                        .try_into()
                        .map_err(|_| Error::Unavailable)?,
                ),
                custody: "persisted",
            },
            processing: Processing {
                validation_status: row.validation_status,
                validation_reason: row.validation_reason,
                owner_status: row.owner_status,
                financial_status: row.financial_status,
            },
        })
    }
}

pub(crate) async fn accept(
    db: &Database,
    producer: &Producer,
    bytes: &[u8],
) -> Result<(bool, ReceiptResponse), Error> {
    let parsed = parse_event(bytes)?;
    let event = &parsed.event;
    producer.check_origin(&event.producer_namespace, &event.owner_ref)?;
    let payload_digest = digest(bytes);
    crate::services::transaction_service::run_journaled(
        db,
        &(db, producer, &parsed, bytes, &payload_digest),
        |session, &(db, producer, parsed, bytes, digest)| Box::pin(accept_in_session(db, session, producer, parsed, bytes, digest)),
        |error| matches!(error, Error::Database(error)
            if error.contains_label("TransientTransactionError") || super::super::ledger::is_duplicate_key_error(error)),
    ).await
}

async fn accept_in_session(
    db: &Database,
    session: &mut ClientSession,
    producer: &Producer,
    parsed: &ParsedEvent,
    bytes: &[u8],
    payload_digest: &str,
) -> Result<(bool, ReceiptResponse), Error> {
    let event = &parsed.event;
    sandbox_runtime::fence_producer(db, session, &producer.authority).await?;
    let streams = db.collection::<StreamRecord>(STREAMS);
    let events = db.collection::<EventRecord>(EVENTS);
    let identity = doc! {"producer_namespace": &producer.namespace, "event_id": &event.event_id};
    if let Some(existing) = events.find_one(identity).session(&mut *session).await? {
        let stream = streams
            .find_one(doc! {"_id":&existing.stream_id})
            .session(&mut *session)
            .await?
            .ok_or(Error::Unavailable)?;
        check_stream(producer, &stream)?;
        if existing.payload.bytes != bytes {
            return Err(Error::PayloadConflict);
        }
        return Ok((false, existing.try_into()?));
    }
    let owner_fingerprint = fingerprint(&event.owner_ref)?;
    let loaded = streams
        .find_one(doc! {"_id": &event.stream_id})
        .session(&mut *session)
        .await?;
    let new_stream = loaded.is_none();
    let mut stream = loaded.unwrap_or_else(|| StreamRecord {
        stream_id: event.stream_id.clone(),
        producer_namespace: producer.namespace.clone(),
        producer_id: producer.authority.id().into(),
        sandbox_id: event.sandbox_id.clone(),
        source_epoch: event.source_epoch.clone(),
        basis: event.basis.as_str().into(),
        owner_fingerprint: owner_fingerprint.clone(),
        owner_id: None,
        highest: 0,
        custody: 0,
        custody_digest: None,
        validated: 0,
        validated_digest: None,
        revision: 0,
        validation_due: false,
        next_attempt_at: super::now(),
    });
    check_stream(producer, &stream)?;
    if stream.sandbox_id != event.sandbox_id
        || stream.source_epoch != event.source_epoch
        || stream.basis != event.basis.as_str()
        || stream.owner_fingerprint != owner_fingerprint
    {
        return Err(Error::SequenceConflict);
    }
    let sequence = event.sequence.bson();
    if events
        .find_one(doc! {"stream_id": &event.stream_id, "sequence":sequence})
        .session(&mut *session)
        .await?
        .is_some()
    {
        return Err(Error::SequenceConflict);
    }

    let now = super::now().timestamp_millis();
    if event.produced_at_ms.bson() > now.saturating_add(CLOCK_TOLERANCE_MS) {
        return Err(Error::ProducedInFuture);
    }
    let row = EventRecord {
        receipt_id: Uuid::new_v4().to_string(),
        producer_namespace: producer.namespace.clone(),
        event_id: event.event_id.clone(),
        stream_id: event.stream_id.clone(),
        sequence,
        payload_digest: payload_digest.into(),
        source_digest: event.source_digest.clone(),
        source_revisions: event
            .source_refs
            .iter()
            .map(|reference| reference.revision.bson())
            .collect(),
        correction: parsed.is_correction(),
        payload: binary(bytes),
        // The producer refuses a receipt that is earlier than its event.
        accepted_at: DateTime::from_millis(now.max(event.produced_at_ms.bson())),
        owner_id: None,
        validation_status: ValidationStatus::Pending,
        validation_reason: if stream.custody == 0 && sequence > 1 {
            Some(ValidationReason::StreamNotOpen)
        } else if sequence > stream.custody.saturating_add(1) {
            Some(ValidationReason::PredecessorMissing)
        } else {
            None
        },
        owner_status: OwnerStatus::Unresolved,
        financial_status: if event.schema_version == 1 || event.basis == Basis::Measured {
            FinancialStatus::Shadow
        } else {
            FinancialStatus::Pending
        },
        hold_reason: None,
        hold_delay_ms: None,
        untried_siblings: None,
        next_attempt_at: DateTime::from_millis(now),
        next_application_fact: 0,
        has_applied_facts: false,
    };
    events.insert_one(&row).session(&mut *session).await?;
    stream.highest = stream.highest.max(sequence);
    if stream.custody.checked_add(1) == Some(sequence) {
        stream.custody = sequence;
        stream.custody_digest = Some(row.payload_digest.clone());
        // The first missing predecessor can free a tail already in custody.
        let projected = db.collection::<Position>(EVENTS);
        let mut cursor = projected
            .find(doc! {"stream_id": &stream.stream_id, "sequence":{"$gt":sequence}})
            .sort(doc! {"sequence":1})
            .projection(doc! {"sequence":1,"payload_digest":1})
            .session(&mut *session)
            .await?;
        while cursor.advance(&mut *session).await? {
            let next = cursor.deserialize_current()?;
            if stream.custody.checked_add(1) != Some(next.sequence) {
                break;
            }
            stream.custody = next.sequence;
            stream.custody_digest = Some(next.payload_digest);
        }
    }
    let previous_revision = stream.revision;
    stream.revision = previous_revision.checked_add(1).ok_or(Error::Unavailable)?;
    stream.validation_due = stream.validated < stream.custody;
    stream.next_attempt_at = super::now();
    if new_stream {
        streams.insert_one(&stream).session(&mut *session).await?;
    } else {
        let outcome = streams
            .update_one(
                doc! {"_id": &stream.stream_id, "revision": previous_revision},
                doc! {"$set": {
                    "highest": stream.highest,
                    "custody": stream.custody,
                    "custody_digest": stream.custody_digest.as_deref(),
                    "revision": stream.revision,
                    "validation_due": stream.validation_due,
                    "next_attempt_at": stream.next_attempt_at,
                }},
            )
            .session(&mut *session)
            .await?;
        if outcome.matched_count != 1 {
            return Err(Error::Unavailable);
        }
    }
    Ok((true, row.try_into()?))
}

#[derive(serde::Deserialize)]
struct Position {
    sequence: i64,
    payload_digest: String,
}

pub(crate) fn check_stream(producer: &Producer, stream: &StreamRecord) -> Result<(), Error> {
    if stream.producer_namespace != producer.namespace
        || stream.producer_id != producer.authority.id()
    {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub(crate) async fn receipt(
    db: &Database,
    producer: &Producer,
    event_id: &str,
) -> Result<ReceiptResponse, Error> {
    if !uuid(event_id) {
        return Err(Error::Invalid);
    }
    let db = durable_database(db);
    let row = db
        .collection::<EventRecord>(EVENTS)
        .find_one(doc! {"producer_namespace": &producer.namespace, "event_id": event_id})
        .await?
        .ok_or(Error::NotFound)?;
    find_stream(&db, producer, &row.stream_id).await?;
    row.try_into()
}

pub(crate) async fn find_stream(
    db: &Database,
    producer: &Producer,
    stream: &str,
) -> Result<StreamRecord, Error> {
    let row = db.collection::<StreamRecord>(STREAMS)
        .find_one(doc! {"_id":stream, "producer_namespace": &producer.namespace, "producer_id": producer.authority.id()})
        .await?.ok_or(Error::NotFound)?;
    Ok(row)
}

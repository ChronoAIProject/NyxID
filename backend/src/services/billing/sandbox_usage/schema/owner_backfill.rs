use futures::TryStreamExt;
use mongodb::{Collection, Database, bson::doc};

use crate::models::sandbox_usage::{
    event::{COLLECTION_NAME as EVENTS, EventRecord},
    stream::{COLLECTION_NAME as STREAMS, StreamRecord},
};

use super::super::{
    Error,
    contract::{digest, parse_event, uuid},
    fingerprint,
    validation::account_subject,
};

const STREAM_PAGE_SIZE: i64 = 32;
const EVENT_BATCH_SIZE: u32 = 16;

pub(super) async fn run(db: &Database) -> Result<(), Error> {
    let streams = db.collection::<StreamRecord>(STREAMS);
    let events = db.collection::<EventRecord>(EVENTS);
    let mut after: Option<String> = None;
    let mut bound = 0_u64;
    loop {
        let mut filter = doc! {"validated": {"$gt": 0}};
        if let Some(after) = after.as_deref() {
            filter.insert("_id", doc! {"$gt": after});
        }
        let page: Vec<StreamRecord> = streams
            .find(filter)
            .sort(doc! {"_id": 1})
            .limit(STREAM_PAGE_SIZE)
            .await?
            .try_collect()
            .await?;
        let Some(tail) = page.last() else {
            tracing::info!(bound, "Sandbox usage stream owner backfill completed");
            return Ok(());
        };
        for stream in &page {
            bound += u64::from(bind_stream(&streams, &events, stream).await?);
        }
        after = Some(tail.stream_id.clone());
    }
}

async fn bind_stream(
    streams: &Collection<StreamRecord>,
    events: &Collection<EventRecord>,
    stream: &StreamRecord,
) -> Result<bool, Error> {
    let mut rows = events
        .find(doc! {
            "stream_id": &stream.stream_id,
            "sequence": {"$gte": 1, "$lte": stream.validated},
            "validation_status": "validated",
            "owner_status": "resolved",
        })
        .sort(doc! {"sequence": 1})
        .batch_size(EVENT_BATCH_SIZE)
        .await?;
    let mut owner_id = stream.owner_id.clone();
    while let Some(row) = rows.try_next().await? {
        let proved = proven_owner(stream, &row)?;
        if owner_id.as_deref().is_some_and(|bound| bound != proved) {
            tracing::warn!("Sandbox usage owner backfill found conflicting proven owners");
            return Err(Error::Unavailable);
        }
        owner_id.get_or_insert_with(|| proved.to_owned());
    }
    let Some(owner_id) = owner_id.filter(|_| stream.owner_id.is_none()) else {
        return Ok(false);
    };
    // A newer validator may bind the same owner while the migration scans.
    let result = streams
        .update_one(
            doc! {"_id": &stream.stream_id, "revision": stream.revision, "owner_id": null},
            doc! {"$set": {"owner_id": &owner_id}},
        )
        .await?;
    if result.matched_count == 1 {
        return Ok(true);
    }
    if streams
        .find_one(doc! {"_id": &stream.stream_id, "owner_id": &owner_id})
        .await?
        .is_some()
    {
        return Ok(false);
    }
    tracing::warn!("Sandbox usage stream changed during owner backfill");
    Err(Error::Unavailable)
}

fn proven_owner<'a>(stream: &StreamRecord, row: &'a EventRecord) -> Result<&'a str, Error> {
    let parsed = parse_event(&row.payload.bytes).map_err(|_| Error::Unavailable)?;
    let event = &parsed.event;
    let owner_id = row.owner_id.as_deref().ok_or(Error::Unavailable)?;
    let matches = uuid(owner_id)
        && owner_id == account_subject(&event.owner_ref)
        && digest(&row.payload.bytes) == row.payload_digest
        && row.producer_namespace == stream.producer_namespace
        && event.event_id == row.event_id
        && event.stream_id == stream.stream_id
        && event.producer_namespace == stream.producer_namespace
        && event.sequence.bson() == row.sequence
        && event.sandbox_id == stream.sandbox_id
        && event.source_epoch == stream.source_epoch
        && event.basis.as_str() == stream.basis
        && fingerprint(&event.owner_ref).map_err(|_| Error::Unavailable)?
            == stream.owner_fingerprint;
    if !matches {
        tracing::warn!("Sandbox usage owner backfill found inconsistent validated evidence");
        return Err(Error::Unavailable);
    }
    Ok(owner_id)
}

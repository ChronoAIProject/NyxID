use crate::crypto::hmac_keys::HmacKeyInit;
use futures::TryStreamExt;
use hmac::{Hmac, Mac};
use mongodb::{Database, bson::doc};
use serde::Serialize;
use sha2::Sha256;

use crate::{
    models::sandbox_usage::event::COLLECTION_NAME as EVENTS,
    services::transaction_service::durable_database,
};

use super::{
    Error, Producer,
    contract::{Number, uuid},
    custody::find_stream,
};

const MAX_RANGES: usize = 512;
const PAGE_SIZE: usize = 64;

fn page_size() -> usize {
    #[cfg(test)]
    if let Ok(size) = super::golden_tests::CURSOR_PAGE_SIZE.try_with(|size| *size) {
        return size;
    }
    PAGE_SIZE
}

#[derive(Serialize)]
pub(crate) struct Page {
    stream_id: String,
    contiguous_custody_sequence: Number,
    custody_chain_head: Option<String>,
    contiguous_validated_sequence: Number,
    validated_chain_head: Option<String>,
    highest_received_sequence: Number,
    missing_ranges: Vec<MissingRange>,
    next_page: Option<String>,
}

#[derive(Clone, Serialize)]
struct MissingRange {
    first: Number,
    last: Number,
}

fn positive(value: i64) -> Result<Number, Error> {
    Ok(Number(value.try_into().map_err(|_| Error::Unavailable)?))
}

fn mac(
    key: &[u8],
    producer: (&str, &str),
    stream: &str,
    revision: i64,
    offset: usize,
) -> Result<Hmac<Sha256>, Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Unavailable)?;
    mac.update(b"sandbox-usage-cursor/v1");
    for value in [
        producer.0,
        producer.1,
        stream,
        &revision.to_string(),
        &offset.to_string(),
    ] {
        mac.update(&(value.len() as u64).to_be_bytes());
        mac.update(value.as_bytes());
    }
    Ok(mac)
}

fn offset(
    token: &str,
    key: &[u8],
    producer: (&str, &str),
    stream: &str,
    live_rev: i64,
) -> Result<usize, Error> {
    let mut fields = token.split('.');
    let revision = fields
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or(Error::CursorConflict)?;
    let offset = fields
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or(Error::CursorConflict)?;
    let proof = fields
        .next()
        .and_then(|s| hex::decode(s).ok())
        .ok_or(Error::CursorConflict)?;
    if fields.next().is_some()
        || revision != live_rev
        || offset == 0
        || offset >= MAX_RANGES
        || !offset.is_multiple_of(page_size())
    {
        return Err(Error::CursorConflict);
    }
    mac(key, producer, stream, revision, offset)?
        .verify_slice(&proof)
        .map_err(|_| Error::CursorConflict)?;
    Ok(offset)
}

pub(in crate::services::billing) fn page_token(
    key: &[u8],
    producer: (&str, &str),
    stream: &str,
    revision: i64,
    offset: usize,
) -> Result<String, Error> {
    let proof = mac(key, producer, stream, revision, offset)?
        .finalize()
        .into_bytes();
    Ok(format!("{revision}.{offset}.{}", hex::encode(proof)))
}

pub(crate) async fn read(
    db: &Database,
    producer: &Producer,
    stream: &str,
    token: Option<&str>,
    key: &[u8],
) -> Result<Page, Error> {
    if !uuid(stream) {
        return Err(Error::Invalid);
    }
    let db = durable_database(db);
    let row = find_stream(&db, producer, stream).await?;
    let identity = (producer.namespace.as_str(), producer.authority.id());
    let offset = token
        .map(|t| offset(t, key, identity, stream, row.revision))
        .transpose()?
        .unwrap_or(0);
    let mut ranges = Vec::new();
    if row.custody < row.highest {
        // Mongo computes predecessor distances from the per-stream sequence index.
        // The response bound applies to gaps rather than evidence rows.
        let mut cursor = db.collection::<mongodb::bson::Document>(EVENTS).aggregate(vec![
            doc! {"$match":{"stream_id":stream,"sequence":{"$gt":row.custody,"$lte":row.highest}}},
            doc! {"$project":{"sequence":1,"_id":0}},
            doc! {"$setWindowFields":{"sortBy":{"sequence":1},"output":
                {"previous":{"$shift":{"output":"$sequence","by":-1,"default":row.custody}}}}},
            doc! {"$match":{"$expr":{"$gt":[{"$subtract":["$sequence","$previous"]},1]}}},
            doc! {"$sort":{"sequence":1}},
            doc! {"$limit":MAX_RANGES as i64 + 1},
        ]).max_time(std::time::Duration::from_secs(2)).await?;
        while let Some(gap) = cursor.try_next().await? {
            let previous = gap.get_i64("previous").map_err(|_| Error::Unavailable)?;
            let next = gap.get_i64("sequence").map_err(|_| Error::Unavailable)?;
            ranges.push(MissingRange {
                first: positive(previous + 1)?,
                last: positive(next - 1)?,
            });
        }
    }
    if find_stream(&db, producer, stream).await?.revision != row.revision {
        return Err(Error::CursorConflict);
    }
    if ranges.len() > MAX_RANGES || ranges.len().div_ceil(page_size()) > 9 {
        tracing::warn!("Sandbox usage cursor exceeds representable gap bound");
        return Err(Error::Unavailable);
    }
    if offset > ranges.len() {
        return Err(Error::CursorConflict);
    }
    let end = (offset + page_size()).min(ranges.len());
    let next_page = (end < ranges.len())
        .then(|| page_token(key, identity, stream, row.revision, end))
        .transpose()?;
    Ok(Page {
        stream_id: row.stream_id,
        contiguous_custody_sequence: positive(row.custody)?,
        custody_chain_head: row.custody_digest,
        contiguous_validated_sequence: positive(row.validated)?,
        validated_chain_head: row.validated_digest,
        highest_received_sequence: positive(row.highest)?,
        missing_ranges: ranges[offset..end].to_vec(),
        next_page,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_token_is_bound_to_the_producer_stream_and_revision() {
        let key = b"fixture-page-key";
        let identity = ("fixture-namespace", "fixture-account");
        let stream = "fixture-stream";
        let revision = 7;
        let token = page_token(key, identity, stream, revision, PAGE_SIZE).unwrap();
        assert_eq!(
            offset(&token, key, identity, stream, revision).unwrap(),
            PAGE_SIZE
        );
        for (producer, stream_id, live_revision) in [
            (("other-namespace", identity.1), stream, revision),
            ((identity.0, "other-account"), stream, revision),
            (identity, "other-stream", revision),
            (identity, stream, revision + 1),
        ] {
            assert!(matches!(
                offset(&token, key, producer, stream_id, live_revision),
                Err(Error::CursorConflict)
            ));
        }
        assert!(matches!(
            offset(&token, key, identity, stream, revision - 1),
            Err(Error::CursorConflict)
        ));
    }

    #[test]
    fn cursor_rejects_invalid_positions_even_with_a_valid_signature() {
        let key = b"fixture-page-key";
        let identity = ("fixture-namespace", "fixture-account");
        for position in [0, PAGE_SIZE + 1, MAX_RANGES] {
            let token = page_token(key, identity, "fixture-stream", 1, position).unwrap();
            assert!(matches!(
                offset(&token, key, identity, "fixture-stream", 1),
                Err(Error::CursorConflict)
            ));
        }
    }
}

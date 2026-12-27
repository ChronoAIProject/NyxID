//! Bounded, newest-first, exactly-once hourly/daily fold, including automatic legacy
//! discovery. The durable batch is the claim. Replicas may help finish it;
//! monotonic per-summary sequence fences make every write replay-safe.
//!
//! Commit order: persist immutable batch -> apply fenced increments -> mark
//! sources -> advance the journal. Never retire a batch before all three writes
//! are acknowledged. This protocol works on standalone MongoDB as well as replica
//! sets and does not rely on leases, process clocks, or an evictable dedupe list.
use super::amounts::credit_expr;
use crate::models::credits::Credits;
use crate::services::job_health::mongo::DbJob;
use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Timelike, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database, IndexModel,
    bson::{self, Bson, Document, doc},
    options::IndexOptions,
};
use sha2::{Digest, Sha256};

use crate::services::admin_usage_service::{meter_flags, meter_group};
use crate::{
    config::AppConfig,
    errors::{AppError, AppResult},
    models::{
        usage_meter::COLLECTION_NAME as METERS,
        usage_rollup_daily::{COLLECTION_NAME as DAILY, UsageRollupDaily},
        usage_rollup_hourly::{COLLECTION_NAME as ROLLUPS, UsageRollupHourly},
        usage_rollup_state::{
            COLLECTION_NAME as STATE, STATE_ID, UsageRollupBatch, UsageRollupState,
        },
    },
};

pub const BATCH_SIZE: i64 = 2_000;
const BOOTSTRAP_BATCH_SIZE: i64 = 200;
// Leave ample room under MongoDB's 16 MiB document limit for the journal
// envelope and the update commands derived from the immutable increments.
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
pub const PENDING_INDEX: &str = "usage_rollup_pending_window";
const DAILY_PENDING_INDEX: &str = "usage_rollup_daily_pending";
const MAX_BATCHES_PER_TICK: usize = 100;
const TICK_BUDGET: Duration = Duration::from_secs(20);
const BACKFILL_TICK_BUDGET: Duration = Duration::from_secs(45);
pub const MEASURES: &[&str] = &[
    "quantity",
    "events",
    "requests",
    "exact_cost_events",
    "legacy_cost_events",
    "legacy_quantity",
    "legacy_allowance_quantity",
    "legacy_grant_cost",
    "gross_cost",
    "wallet_cost",
    "grant_cost",
    "allowance_cost",
    "prompt_tokens",
    "completion_tokens",
    "cached_tokens",
    "cache_creation_tokens",
    "audio_input_tokens",
    "audio_output_tokens",
    "image_input_tokens",
    "image_output_tokens",
    "rows_folded",
];
/// Metered-only measures added after the v4 covering indexes.
const AUDIO_MEASURES: &[&str] = &["audio_input_tokens", "audio_output_tokens"];
const IMAGE_MEASURES: &[&str] = &["image_input_tokens", "image_output_tokens"];
pub const DIMENSIONS: &[&str] = &[
    "actor",
    "owner",
    "service_id",
    "service_slug",
    "class",
    "metric",
    "code",
    "layer",
    "model",
    "billable",
];

pub fn hour(time: DateTime<Utc>) -> DateTime<Utc> {
    time - chrono::Duration::seconds(i64::from(time.minute() * 60 + time.second()))
        - chrono::Duration::nanoseconds(i64::from(time.nanosecond()))
}

pub fn day(time: DateTime<Utc>) -> DateTime<Utc> {
    hour(time) - chrono::Duration::hours(i64::from(time.hour()))
}

pub fn cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    now - chrono::Duration::seconds(60)
}

pub fn tick_budget(watermark: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    if watermark < now - chrono::Duration::hours(2) {
        BACKFILL_TICK_BUDGET
    } else {
        TICK_BUDGET
    }
}

/// A full equality prefix includes missing pre-deployment markers as null.
/// Unlike a partial missing-field index (unsupported by MongoDB), this index
/// serves backfill and the live tail from the first deployment onward.
pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "api_key_id": 1, "event_type": 1, "user_id": 1 })
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "credential_api_key_id": 1, "user_id": 1 })
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "rotation_predecessor_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("api_keys_rotation_predecessor_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(
                            doc! { "rotation_predecessor_id": { "$type": "string" } },
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    let view = mongodb::options::CreateCollectionOptions::builder()
        .view_on(crate::models::api_key::COLLECTION_NAME.to_string())
        .pipeline(vec![doc! { "$project": { "_id": 1, "user_id": 1, "rotation_predecessor_id": 1, "assistant_usage": 1 } }]).build();
    if let Err(error) = db
        .create_collection("usage_api_key_lineage")
        .with_options(view)
        .await
        && !matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(command) if command.code == 48)
    {
        return Err(error);
    }
    let meters = db.collection::<Document>(METERS);
    for (name, keys) in [
        (
            PENDING_INDEX,
            doc! { "rollup_pending": 1, "status": 1, "created_at": -1 },
        ),
        (
            "usage_rollup_actor_window",
            doc! { "actor_user_id": 1, "created_at": -1 },
        ),
    ] {
        meters
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(IndexOptions::builder().name(name.to_string()).build())
                    .build(),
            )
            .await?;
    }
    db.collection::<Document>(ROLLUPS)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "daily_pending": 1, "hour": -1 })
                .options(
                    IndexOptions::builder()
                        .name(DAILY_PENDING_INDEX.to_owned())
                        .build(),
                )
                .build(),
        )
        .await?;
    for (collection, bucket) in [(ROLLUPS, "hour"), (DAILY, "day")] {
        for keys in [
            doc! { bucket: 1 },
            doc! { "actor": 1, bucket: 1 },
            doc! { "owner": 1, bucket: 1 },
        ] {
            db.collection::<Document>(collection)
                .create_index(IndexModel::builder().keys(keys).build())
                .await?;
        }
        // Cover the common single-partition reduction: fetching tens of thousands
        // of hourly BSON documents defeats the production dashboard budget even
        // after removing raw edge scans. All values are scalar or embedded objects
        // (never arrays), so these indexes can answer the reduction without FETCH.
        for (name, mut keys) in [
            ("usage_rollup_reduce_window", doc! { bucket: 1 }),
            (
                "usage_rollup_reduce_actor",
                doc! { "actor": 1, bucket: 1, "owner": 1 },
            ),
            (
                "usage_rollup_reduce_owner",
                doc! { "owner": 1, bucket: 1, "actor": 1 },
            ),
        ] {
            keys.insert("single_display_key", 1);
            let mut legacy_keys = keys.clone();
            let mut nested_keys = keys.clone();
            let mut v4_keys = keys.clone();
            let mut v5_keys = keys.clone();
            for field in MEASURES.iter().filter(|field| **field != "rows_folded") {
                // Retired definitions predate the audio measures.
                let historical = !AUDIO_MEASURES.contains(field) && !IMAGE_MEASURES.contains(field);
                if historical {
                    legacy_keys.insert(legacy_measure(field), 1);
                }
                if money_measure(field) {
                    nested_keys.insert(format!("query_costs.{field}"), 1);
                    v4_keys.insert(format!("query_{field}"), 1);
                    v5_keys.insert(format!("query_{field}"), 1);
                    keys.insert(format!("query_{field}"), 1);
                } else {
                    if historical {
                        nested_keys.insert(*field, 1);
                        v4_keys.insert(*field, 1);
                    }
                    if !IMAGE_MEASURES.contains(field) {
                        v5_keys.insert(*field, 1);
                    }
                    keys.insert(*field, 1);
                }
            }
            // Cutover materializes every exact cost key before readers use
            // this covering index. No legacy fallback or whole-object copy
            // is needed in each index entry.
            let summaries = db.collection::<Document>(collection);
            summaries
                .create_index(
                    IndexModel::builder()
                        .keys(keys)
                        .options(
                            IndexOptions::builder()
                                .name(format!("{name}_exact_v6"))
                                .build(),
                        )
                        .build(),
                )
                .await?;
            let indexes: Vec<_> = summaries.list_indexes().await?.try_collect().await?;
            for (old_name, old_keys) in [
                (name.to_owned(), legacy_keys),
                (format!("{name}_exact_v3"), nested_keys),
                (format!("{name}_exact_v4"), v4_keys),
                (format!("{name}_exact_v5"), v5_keys),
            ] {
                let obsolete = indexes.iter().any(|index| {
                    index.options.as_ref().and_then(|o| o.name.as_deref()) == Some(&old_name)
                        && index.keys == old_keys
                });
                if obsolete && let Err(error) = summaries.drop_index(&old_name).await {
                    let disappeared = matches!(
                        error.kind.as_ref(),
                        mongodb::error::ErrorKind::Command(command) if command.code == 27
                    );
                    if !disappeared {
                        return Err(error);
                    }
                }
            }
        }

        // Most summaries contain one display partition and use the main hour
        // index. This small partial index prevents scanning them a second time
        // when expanding multi-partition (or older unaccelerated) summaries.
        db.collection::<Document>(collection)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { bucket: 1 })
                    .options(
                        IndexOptions::builder()
                            .name(format!("usage_rollup_partitioned_{bucket}"))
                            .partial_filter_expression(doc! { "single_display_key": null })
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    Ok(())
}

pub fn pending_filter(cutoff: DateTime<Utc>) -> Document {
    doc! {
        "rollup_pending": { "$in": [true, null] },
        "status": { "$in": ["finalized", "dead_letter"] },
        "created_at": { "$lt": bson::DateTime::from_chrono(cutoff) },
        "quantity": { "$ne": null },
        "$and": [
            { "$or": [{ "status": "finalized" }, { "forwarded": true }] },
            // Finalization fixes free-row measurements. Charged rows remain live
            // until wallet release and funding settlement have both completed.
            // Old released rows without a funding object are immutable legacy.
            { "$or": [ { "wallet_id": null }, { "released": true, "$and": [
                { "$or": [ { "funding": null }, { "funding.settled": true } ] },
                // Exact settlements do not wait for Lago availability. Before
                // ack, require forwarded=true: a permanent Lago rejection can
                // move finalized -> dead_letter, whose dashboard predicate
                // excludes unforwarded rows. Forwarded never reverts to false.
                { "$or": [
                    { "lago_acked": true }, { "status": "dead_letter" },
                    { "forwarded": true, "$or": [
                        { "funding.total_charge": { "$ne": null } },
                        {
                            "funding.total_charge": { "$exists": false },
                            "funding.total_charge_micros": { "$ne": null },
                        },
                    ] },
                ] },
            ] } ] },
        ],
    }
}

pub async fn state(db: &Database) -> AppResult<Option<UsageRollupState>> {
    // Readers must not enable the daily tier from a local, not-yet-committed
    // readiness marker and then aggregate an older majority snapshot.
    let state = db
        .collection_with_options::<UsageRollupState>(
            STATE,
            mongodb::options::CollectionOptions::builder()
                .read_concern(mongodb::options::ReadConcern::majority())
                .build(),
        )
        .find_one(doc! { "_id": STATE_ID })
        .await?;
    if state.as_ref().is_some_and(|s| {
        s.sequence < 0
            || s.sequence == i64::MAX
            || s.batch.as_ref().is_some_and(|batch| {
                batch.sequence != s.sequence + 1
                    || (batch.hourly_sources && !batch.daily)
                    || batch.row_ids.is_empty()
                    || batch.row_ids.len() > BATCH_SIZE as usize
                    || batch.increments.is_empty()
            })
    }) {
        return Err(AppError::Internal("Invalid usage rollup state".into()));
    }
    Ok(state)
}

pub fn handover_valid(
    before: &Option<UsageRollupState>,
    after: &Option<UsageRollupState>,
    active: bool,
    snapshot: bool,
) -> bool {
    snapshot
        || (!active
            && after.as_ref().is_none_or(|state| state.batch.is_none())
            && before.as_ref().map(|state| state.sequence).unwrap_or(0)
                == after.as_ref().map(|state| state.sequence).unwrap_or(0))
}

async fn required_state(db: &Database) -> AppResult<UsageRollupState> {
    state(db)
        .await?
        .ok_or_else(|| AppError::Internal("Missing usage rollup state".into()))
}

async fn initialize(db: &Database) -> AppResult<()> {
    let result = db.collection::<Document>(STATE).update_one(doc! { "_id": STATE_ID }, doc! { "$setOnInsert": {
        "sequence": 0_i64, "batch": null, "rolled_up_through": bson::DateTime::from_chrono(DateTime::UNIX_EPOCH),
    } }).upsert(true).await;
    match result {
        Ok(_) => Ok(()),
        Err(error) if matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(e)) if e.code == 11000) => {
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

async fn claim(
    db: &Database,
    current: &UsageRollupState,
    cutoff: DateTime<Utc>,
) -> AppResult<Option<UsageRollupBatch>> {
    if !current.daily_ready {
        let mut sources = db
            .collection::<UsageRollupHourly>(ROLLUPS)
            .find(doc! { "daily_pending": { "$in": [true, null] } })
            .hint(mongodb::options::Hint::Name(DAILY_PENDING_INDEX.to_owned()))
            .sort(doc! { "hour": -1 })
            .limit(BOOTSTRAP_BATCH_SIZE)
            .await?;
        let mut batch = UsageRollupBatch {
            sequence: current.sequence + 1,
            daily: true,
            hourly_sources: true,
            row_ids: Vec::new(),
            increments: Vec::new(),
            claimed_at: Utc::now(),
        };
        let mut bytes = serialized_batch_size(&batch)?;
        while let Some(increment) = sources.try_next().await? {
            if !append_bootstrap_increment(&mut batch, &mut bytes, increment)? {
                break;
            }
        }
        if !batch.increments.is_empty() {
            return publish_batch(db, current, batch, None).await;
        }
        let result = db
            .collection::<Document>(STATE)
            .update_one(
                doc! { "_id": STATE_ID, "sequence": current.sequence, "batch": null },
                doc! { "$set": { "daily_ready": true } },
            )
            .await?;
        if result.matched_count == 0 {
            return Ok(None);
        }
    }
    let rows: Vec<Document> = db
        .collection::<Document>(METERS)
        .find(pending_filter(cutoff))
        .hint(mongodb::options::Hint::Name(PENDING_INDEX.into()))
        .sort(doc! { "created_at": -1 })
        .projection(doc! { "_id": 1 })
        .limit(BATCH_SIZE)
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        // Only a gap-free sweep can move the watermark; never infer it from the
        // newest folded row during newest-first history backfill.
        let remaining = db.collection::<Document>(METERS).find_one(doc! {
            "rollup_pending": { "$in": [true, null] }, "status": { "$in": ["finalized", "dead_letter"] },
            "quantity": { "$ne": null }, "created_at": { "$lt": bson::DateTime::from_chrono(cutoff) },
            "$or": [{ "status": "finalized" }, { "forwarded": true }],
        }).hint(mongodb::options::Hint::Name(PENDING_INDEX.into()))
            .projection(doc! { "created_at": 1 }).sort(doc! { "created_at": 1 }).await?;
        let watermark = remaining
            .map(|r| {
                r.get_datetime("created_at")
                    .map(|t| t.to_chrono())
                    .map_err(|_| AppError::Internal("Invalid usage source timestamp".into()))
            })
            .transpose()?
            .unwrap_or(cutoff);
        db.collection::<Document>(STATE)
            .update_one(
                doc! { "_id": STATE_ID, "sequence": current.sequence, "batch": null },
                doc! { "$set": { "rolled_up_through": bson::DateTime::from_chrono(watermark) } },
            )
            .await?;
        return Ok(None);
    }
    let ids: Vec<String> = rows
        .iter()
        .map(|r| {
            r.get_str("_id")
                .map(str::to_owned)
                .map_err(|e| AppError::Internal(e.to_string()))
        })
        .collect::<AppResult<_>>()?;
    let mut batch = UsageRollupBatch {
        sequence: current.sequence + 1,
        daily: true,
        hourly_sources: false,
        row_ids: ids,
        increments: Vec::new(),
        claimed_at: Utc::now(),
    };
    loop {
        batch.increments = raw_increments(db, &batch.row_ids, batch.sequence).await?;
        if serialized_batch_size(&batch)? <= MAX_BATCH_BYTES {
            return publish_batch(db, current, batch, Some(cutoff)).await;
        }
        if batch.row_ids.len() == 1 {
            return Err(oversized_source_error());
        }
        // Reaggregate precisely this prefix; truncating only the source IDs
        // would leave unclaimed rows in the increments and double count later.
        // Halving bounds even a pathological claim to at most 12 aggregations.
        batch.row_ids.truncate(batch.row_ids.len() / 2);
    }
}

fn oversized_source_error() -> AppError {
    AppError::Internal("Single usage rollup source exceeds journal byte budget".into())
}

fn serialized_batch_size(batch: &UsageRollupBatch) -> AppResult<usize> {
    bson::to_vec(batch)
        .map(|bytes| bytes.len())
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// Account for both BSON array entries without serializing the entire prefix
/// for every candidate. Publication verifies the actual complete BSON size.
fn append_bootstrap_increment(
    batch: &mut UsageRollupBatch,
    bytes: &mut usize,
    increment: UsageRollupHourly,
) -> AppResult<bool> {
    let increment_bytes = bson::to_vec(&increment)
        .map_err(|e| AppError::Internal(e.to_string()))?
        .len();
    // Each array element has a type byte and a nul-terminated decimal index;
    // the row ID string also has an i32 length and a nul terminator.
    let entry_overhead = 2 + batch.row_ids.len().to_string().len();
    let next_bytes = *bytes + 2 * entry_overhead + 5 + increment.id.len() + increment_bytes;
    if next_bytes > MAX_BATCH_BYTES {
        if batch.row_ids.is_empty() {
            return Err(oversized_source_error());
        }
        return Ok(false);
    }
    batch.row_ids.push(increment.id.clone());
    batch.increments.push(increment);
    *bytes = next_bytes;
    Ok(true)
}

async fn raw_increments(
    db: &Database,
    ids: &[String],
    sequence: i64,
) -> AppResult<Vec<UsageRollupHourly>> {
    let mut group = meter_group(true);
    let key = group
        .get_document_mut("_id")
        .map_err(|_| AppError::Internal("Invalid usage group key".into()))?;
    key.insert(
        "hour",
        doc! { "$dateTrunc": { "date": "$created_at", "unit": "hour", "timezone": "UTC" } },
    );
    key.insert("exact", "$exact");
    key.insert(
        "user_service_id",
        doc! { "$ifNull": ["$user_service_id", null] },
    );
    group.insert("rows_folded", doc! { "$sum": 1_i64 });
    let mut groups: Vec<Document> = db
        .collection::<Document>(METERS)
        .aggregate(vec![
            doc! { "$match": { "_id": { "$in": ids } } },
            meter_flags(),
            doc! { "$group": group },
        ])
        .await?
        .try_collect()
        .await?;
    let mut combined = std::collections::BTreeMap::<String, Document>::new();
    for group in &mut groups {
        let Some(Bson::Document(mut key)) = group.remove("_id") else {
            return Err(AppError::Internal("Missing usage group key".into()));
        };
        let mut partition_key = Document::new();
        // Keep replay identities stable across replicas. Exact connection is
        // additive partition metadata, like the API key, not a new bucket key.
        for field in ["api_key", "acked", "user_service_id", "assistant_source"] {
            if let Some(value) = key.remove(field)
                && (!["user_service_id", "assistant_source"].contains(&field)
                    || !matches!(value, Bson::Null))
            {
                partition_key.insert(field, value);
            }
        }
        let hash = hex::encode(Sha256::digest(
            bson::to_vec(&key).map_err(|e| AppError::Internal(e.to_string()))?,
        ));
        group.extend(key);
        group.insert("_id", &hash);
        group.insert("last_batch", sequence);
        // Mongo sums of exact micros use Decimal128. Clamp as integers before
        // persistence, never by round-tripping through floating point.
        for field in MEASURES {
            if money_measure(field) {
                continue;
            }
            if let Some(Bson::Decimal128(value)) = group.get(*field) {
                let value = value
                    .to_string()
                    .parse::<i128>()
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                group.insert(
                    *field,
                    value.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                );
            }
        }
        // Partition keys are encoded as hex BSON to be safe Mongo field names.
        // Values retain the exact original group shape, including missing ack.
        let mut partitions = Document::new();
        if group.get_bool("billable").unwrap_or(false)
            || partition_key.contains_key("assistant_source")
        {
            let encoded = hex::encode(
                bson::to_vec(&partition_key).map_err(|e| AppError::Internal(e.to_string()))?,
            );
            let mut partition = doc! { "key": partition_key };
            for field in MEASURES {
                partition.insert(*field, group.get(*field).cloned().unwrap_or(Bson::Int64(0)));
            }
            partitions.insert(encoded, partition);
        }
        group.insert("cost_partitions", partitions.clone());
        if let Some(existing) = combined.get_mut(&hash) {
            add_measures(existing, group)?;
            existing
                .get_document_mut("cost_partitions")
                .map_err(|_| AppError::Internal("Invalid usage cost partitions".into()))?
                .extend(partitions);
        } else {
            combined.insert(hash, group.clone());
        }
    }
    combined
        .into_values()
        .map(|group| bson::from_document(group).map_err(|e| AppError::Internal(e.to_string())))
        .collect()
}

async fn publish_batch(
    db: &Database,
    current: &UsageRollupState,
    batch: UsageRollupBatch,
    cutoff: Option<DateTime<Utc>>,
) -> AppResult<Option<UsageRollupBatch>> {
    if serialized_batch_size(&batch)? > MAX_BATCH_BYTES {
        return Err(AppError::Internal(
            "Usage rollup batch exceeds journal byte budget".into(),
        ));
    }
    let mut update = doc! { "$set": {
        "batch": storage_document(&batch)?,
    } };
    if let Some(cutoff) = cutoff {
        update.insert(
            "$max",
            doc! { "folded_before": bson::DateTime::from_chrono(cutoff) },
        );
    }
    let result = db
        .collection::<Document>(STATE)
        .update_one(
            doc! { "_id": STATE_ID, "sequence": current.sequence, "batch": null },
            update,
        )
        .await?;
    Ok((result.modified_count == 1).then_some(batch))
}

// These documents go straight back to Mongo. BSON's default human-readable
// document serializer needlessly formats and reparses every Decimal128 through
// Extended JSON; binary mode preserves the same BSON values directly.
fn storage_document<T: serde::Serialize>(value: &T) -> AppResult<Document> {
    bson::to_raw_document_buf(value)
        .map_err(|error| AppError::Internal(error.to_string()))?
        .to_document()
        .map_err(|error| AppError::Internal(error.to_string()))
}

fn integer(value: Option<&Bson>) -> i64 {
    match value {
        Some(Bson::Int32(n)) => i64::from(*n),
        Some(Bson::Int64(n)) => *n,
        _ => 0,
    }
}
fn saturated_add(existing: Bson, delta: Bson) -> Bson {
    doc! { "$toLong": { "$min": [i64::MAX, { "$add": [
        { "$toDecimal": { "$ifNull": [existing, 0_i64] } },
        { "$toDecimal": { "$ifNull": [delta, 0_i64] } },
    ] }] } }
    .into()
}

async fn write_command(
    db: &Database,
    mut command: Document,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    if session.is_none() {
        command.insert("writeConcern", doc! { "w": "majority", "j": true });
    }
    let command = db.run_command(command);
    let result = match session {
        Some(session) => command.session(session).await?,
        None => command.await?,
    };
    if result
        .get_array("writeErrors")
        .is_ok_and(|errors| !errors.is_empty())
        || result.contains_key("writeConcernError")
    {
        return Err(AppError::Internal(
            "Usage rollup batch write failed; durable batch retained for retry".into(),
        ));
    }
    Ok(())
}

async fn apply(
    db: &Database,
    batch: &UsageRollupBatch,
    mut session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    if !batch.hourly_sources {
        let increments = batch
            .increments
            .iter()
            .map(storage_document)
            .collect::<AppResult<Vec<_>>>()?;
        apply_increments(
            db,
            ROLLUPS,
            batch.sequence,
            increments,
            batch.daily,
            session.as_deref_mut(),
        )
        .await?;
    }
    if batch.daily {
        let increments = daily_increments(&batch.increments)?
            .iter()
            .map(storage_document)
            .collect::<AppResult<Vec<_>>>()?;
        apply_increments(db, DAILY, batch.sequence, increments, false, session).await?;
    }
    Ok(())
}

/// Collapse hours within one immutable batch, preserving every legacy cost
/// partition. The per-day fence is the SAME global sequence as the hourly tier.
fn daily_increments(increments: &[UsageRollupHourly]) -> AppResult<Vec<UsageRollupDaily>> {
    let mut combined = std::collections::BTreeMap::<String, Document>::new();
    for increment in increments {
        let mut source = storage_document(increment)?;
        // Copy only accounting data. Hourly bootstrap markers, sequence fences
        // and query accelerators are not daily increment inputs; apply sets the
        // batch fence and recomputes accelerators from the resulting daily sums.
        let mut group = Document::new();
        for field in DIMENSIONS
            .iter()
            .chain(MEASURES)
            .chain([&"exact", &"cost_partitions"])
        {
            if let Some(value) = source.remove(*field) {
                group.insert(*field, value);
            }
        }
        group.insert("day", bson::DateTime::from_chrono(day(increment.hour)));
        group.insert("last_batch", 0_i64);
        let mut key = Document::new();
        for field in DIMENSIONS.iter().chain([&"exact", &"day"]) {
            key.insert(*field, group.get(*field).cloned().unwrap_or(Bson::Null));
        }
        let hash = hex::encode(Sha256::digest(
            bson::to_vec(&key).map_err(|e| AppError::Internal(e.to_string()))?,
        ));
        group.insert("_id", &hash);
        if let Some(existing) = combined.get_mut(&hash) {
            add_measures(existing, &group)?;
            let parts = group
                .get_document("cost_partitions")
                .map_err(|_| AppError::Internal("Invalid usage cost partitions".into()))?;
            let existing_parts = existing
                .get_document_mut("cost_partitions")
                .map_err(|_| AppError::Internal("Invalid usage cost partitions".into()))?;
            for (key, value) in parts {
                let value = value
                    .as_document()
                    .ok_or_else(|| AppError::Internal("Invalid usage cost partition".into()))?;
                if let Ok(existing) = existing_parts.get_document_mut(key) {
                    add_measures(existing, value)?;
                } else {
                    existing_parts.insert(key, value.clone());
                }
            }
        } else {
            combined.insert(hash, group);
        }
    }
    combined
        .into_values()
        .map(|group| bson::from_document(group).map_err(|e| AppError::Internal(e.to_string())))
        .collect()
}

pub(crate) fn legacy_measure(field: &str) -> String {
    if field == "legacy_grant_cost" {
        "legacy_grant".to_string()
    } else if money_measure(field) {
        format!("{field}_micros")
    } else {
        field.to_string()
    }
}

fn money_measure(field: &str) -> bool {
    matches!(
        field,
        "legacy_grant_cost" | "gross_cost" | "wallet_cost" | "grant_cost" | "allowance_cost"
    )
}

fn add_measures(existing: &mut Document, delta: &Document) -> AppResult<()> {
    for field in MEASURES {
        if money_measure(field) {
            let current = Credits::from_bson(
                existing
                    .get(*field)
                    .or_else(|| existing.get(legacy_measure(field)))
                    .cloned()
                    .unwrap_or(Bson::Int64(0)),
                1_000_000,
            )?;
            let delta = Credits::from_bson(
                delta
                    .get(*field)
                    .or_else(|| delta.get(legacy_measure(field)))
                    .cloned()
                    .unwrap_or(Bson::Int64(0)),
                1_000_000,
            )?;
            existing.insert(*field, current.checked_add(delta)?);
        } else {
            existing.insert(
                *field,
                integer(existing.get(*field)).saturating_add(integer(delta.get(*field))),
            );
        }
    }
    Ok(())
}

fn add_measure(field: &str, current: Bson, delta: Bson) -> Bson {
    if money_measure(field) {
        let current = if let Bson::Document(mut old) = current.clone() {
            if let Ok(get) = old.get_document_mut("$getField") {
                get.insert("field", legacy_measure(field));
            }
            doc! { "$ifNull": [current, credit_expr(old)] }.into()
        } else {
            credit_expr(current)
        };
        doc! { "$add": [current, credit_expr(delta)] }.into()
    } else {
        saturated_add(current, delta)
    }
}

async fn apply_increments(
    db: &Database,
    collection: &str,
    sequence: i64,
    increments: Vec<Document>,
    daily_complete: bool,
    mut session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    let mut inserts = Vec::with_capacity(increments.len());
    let mut deltas = Document::new();
    let mut ids = Vec::with_capacity(increments.len());
    for mut initial in increments {
        let id = initial
            .get_str("_id")
            .map_err(|_| AppError::Internal("Missing usage increment id".into()))?
            .to_owned();
        initial.remove("_id");
        deltas.insert(&id, initial.clone());
        ids.push(id.clone());
        for field in MEASURES {
            initial.insert(*field, 0_i64);
        }
        initial.insert("cost_partitions", Document::new());
        initial.insert("last_batch", 0_i64);
        inserts
            .push(doc! { "q": { "_id": &id }, "u": { "$setOnInsert": initial }, "upsert": true });
    }
    // Small idempotent initializers avoid generating a distinct arithmetic
    // program for each summary. The shared update below is compiled once.
    for chunk in inserts.chunks(100) {
        write_command(
            db,
            doc! { "update": collection, "updates": chunk.to_vec(), "ordered": false },
            session.as_deref_mut(),
        )
        .await?;
    }
    let mut set = doc! { "last_batch": sequence };
    if daily_complete {
        set.insert("daily_pending", false);
    }
    for field in MEASURES {
        set.insert(
            *field,
            add_measure(
                field,
                format!("${field}").into(),
                format!("$delta.{field}").into(),
            ),
        );
    }
    let mut partition = doc! { "key": "$$this.v.key" };
    for field in MEASURES {
        partition.insert(*field, add_measure(field,
            doc! { "$getField": { "field": *field, "input": { "$getField": { "field": "$$this.k", "input": { "$ifNull": ["$cost_partitions", {}] } } } } }.into(),
            format!("$$this.v.{field}").into(),
        ));
    }
    set.insert(
        "cost_partitions",
        doc! { "$arrayToObject": { "$concatArrays": [
            { "$objectToArray": { "$ifNull": ["$cost_partitions", {}] } },
            { "$map": { "input": { "$objectToArray": "$delta.cost_partitions" },
                "in": { "k": "$$this.k", "v": partition } } },
        ] } },
    );
    let mut display_key = Document::new();
    for field in meter_group(true)
        .get_document("_id")
        .map_err(|_| AppError::Internal("Invalid usage group key".into()))?
        .keys()
    {
        display_key.insert(
            field,
            match field.as_str() {
                "assistant_source" => {
                    doc! { "$ifNull": ["$$part.v.key.assistant_source", null] }.into()
                }
                "api_key" => doc! { "$ifNull": ["$$part.v.key.api_key", null] }.into(),
                "acked" => Bson::String("$$part.v.key.acked".into()),
                _ => Bson::String(format!("${field}")),
            },
        );
    }
    let mut query_costs = Document::new();
    for field in [
        "gross_cost",
        "wallet_cost",
        "grant_cost",
        "allowance_cost",
        "legacy_grant_cost",
    ] {
        query_costs.insert(field, doc! { "$toDecimal": format!("${field}") });
    }
    let mut accelerators = doc! {
        "single_display_key": { "$let": {
            "vars": { "part": { "$arrayElemAt": [{ "$objectToArray": "$cost_partitions" }, 0] } },
            "in": { "$cond": [ { "$or": [{ "$eq": [{ "$size": { "$objectToArray": "$cost_partitions" } }, 0] }, { "$eq": ["$$part.v.rows_folded", "$rows_folded"] }] }, display_key, null ] },
        } },
        "query_costs": &query_costs,
    };
    // Flat aliases let Mongo's covered SBE group consume index slots directly.
    // Dotted paths otherwise rebuild and traverse an object for every row.
    for (field, value) in query_costs {
        accelerators.insert(format!("query_{field}"), value);
    }
    let command = doc! { "update": collection, "updates": [{
        "q": { "_id": { "$in": ids }, "last_batch": { "$lt": sequence } },
        "u": [
            { "$set": { "delta": { "$getField": { "field": "$_id", "input": { "$literal": deltas } } } } },
            { "$set": set }, { "$set": accelerators }, { "$unset": "delta" },
        ], "multi": true,
    }] };
    write_command(db, command, session).await
}

async fn finish(
    db: &Database,
    batch: &UsageRollupBatch,
    now: DateTime<Utc>,
    mut session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    let sources = db.collection::<Document>(if batch.hourly_sources {
        ROLLUPS
    } else {
        METERS
    });
    let (marker, update): (&str, mongodb::options::UpdateModifications) = if batch.hourly_sources {
        (
            "daily_pending",
            doc! { "$set": { "daily_pending": false } }.into(),
        )
    } else {
        let expires_at = bson::DateTime::from_chrono(
            now + chrono::Duration::days(super::reconcile::ACKED_RETENTION_DAYS),
        );
        (
            "rollup_pending",
            vec![doc! { "$set": {
                "rollup_pending": false,
                "rolled_up_at": bson::DateTime::from_chrono(batch.claimed_at),
                "expires_at": { "$cond": [
                    { "$and": [
                        { "$eq": [{ "$ifNull": ["$wallet_id", null] }, null] },
                        { "$eq": [{ "$ifNull": ["$expires_at", null] }, null] },
                    ] },
                    expires_at,
                    "$expires_at",
                ] },
            } }]
            .into(),
        )
    };
    let action = sources.update_many(
        doc! { "_id": { "$in": &batch.row_ids }, marker: { "$in": [true, null] } },
        update,
    );
    match session.as_deref_mut() {
        Some(session) => action.session(session).await?,
        None => action.await?,
    };
    let states = db.collection::<Document>(STATE);
    let action = states.update_one(
        doc! { "_id": STATE_ID, "batch.sequence": batch.sequence },
        doc! { "$set": { "sequence": batch.sequence, "batch": null } },
    );
    match session {
        Some(session) => action.session(session).await?,
        None => action.await?,
    };
    Ok(())
}

/// One batch (<= 2,000 rows). Any replica can resume the same immutable claim:
/// no need to steal a lease whose former owner may still be running.
pub async fn fold_once(db: &Database, now: DateTime<Utc>) -> AppResult<usize> {
    // Persist the claim and source marks through replica failover as well as
    // process death. Standalone MongoDB also accepts majority+journal writes.
    let durable = db.client().database_with_options(
        db.name(),
        mongodb::options::DatabaseOptions::builder()
            .write_concern(
                mongodb::options::WriteConcern::builder()
                    .w(mongodb::options::Acknowledgment::Majority)
                    .journal(true)
                    .build(),
            )
            .build(),
    );
    let db = &durable;
    initialize(db).await?;
    let current = required_state(db).await?;
    let batch = match current.batch {
        Some(batch) => batch,
        None => match claim(db, &current, cutoff(now)).await? {
            Some(batch) => batch,
            None => return Ok(0),
        },
    };
    #[cfg(test)]
    if let Ok((claimed, resume)) = TEST_FOLD_PAUSE.try_with(Clone::clone) {
        claimed.notify_one();
        resume.notified().await;
    }
    if supports_transactions(db).await? {
        let mut session = db.client().start_session().await?;
        let db = db.clone();
        let transaction_batch = batch.clone();
        session
            .start_transaction()
            .write_concern(
                mongodb::options::WriteConcern::builder()
                    .w(mongodb::options::Acknowledgment::Majority)
                    .journal(true)
                    .build(),
            )
            .and_run2(async move |session| {
                let operation: AppResult<()> = async {
                    apply(&db, &transaction_batch, Some(&mut *session)).await?;
                    finish(&db, &transaction_batch, Utc::now(), Some(&mut *session)).await
                }
                .await;
                crate::services::api_key_mutation_service::transaction_result(operation)
            })
            .await
            .map_err(crate::services::api_key_mutation_service::map_transaction_error)?;
    } else {
        apply(db, &batch, None).await?;
        finish(db, &batch, Utc::now(), None).await?;
    }
    Ok(batch.row_ids.len())
}

pub async fn supports_transactions(db: &Database) -> AppResult<bool> {
    let hello = db.run_command(doc! { "hello": 1 }).await?;
    Ok(hello.contains_key("setName") || hello.get_str("msg").ok() == Some("isdbgrid"))
}

pub fn spawn_worker(db: Database, config: Arc<AppConfig>) -> Option<tokio::task::JoinHandle<()>> {
    let seconds = config.billing_reconcile_interval_secs.min(60);
    if seconds == 0 {
        return None;
    }
    Some(
        crate::services::shutdown::process().spawn_recurring(DbJob::BillingUsage, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(seconds));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let Some(_work) = crate::services::shutdown::process()
                    .tick(&mut interval)
                    .await
                else {
                    break;
                };
                let start = std::time::Instant::now();
                let budget = match state(&db).await {
                    Ok(state) => tick_budget(
                        state
                            .filter(|s| s.daily_ready)
                            .map(|s| s.rolled_up_through)
                            .unwrap_or(DateTime::UNIX_EPOCH),
                        Utc::now(),
                    ),
                    Err(_) => {
                        tracing::warn!("Usage rollup state unavailable; retrying next tick");
                        continue;
                    }
                };
                let mut folded = 0;
                for _ in 0..MAX_BATCHES_PER_TICK {
                    match fold_once(&db, Utc::now()).await {
                        Ok(0) => break,
                        Ok(rows) => folded += rows,
                        Err(_) => {
                            tracing::warn!("Usage rollup batch retained for retry");
                            break;
                        }
                    }
                    if start.elapsed() >= budget {
                        break;
                    }
                }
                tracing::debug!(rows_folded = folded, "Usage rollup tick completed");
            }
        }),
    )
}

pub(crate) mod allowance_index;
pub(super) mod retention;

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_FOLD_PAUSE: (std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>);
}

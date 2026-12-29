use std::collections::BTreeMap;

use crate::crypto::hmac_keys::HmacKeyInit;
use chrono::{DateTime, TimeZone, Utc};
use futures::TryStreamExt;
use hmac::{Hmac, Mac};
use mongodb::bson::doc;
use rand::RngExt;
use serde::Serialize;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::errors::{AppError, AppResult};
use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};

type HmacSha256 = Hmac<Sha256>;

pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
const RECORD_SEPARATOR: u8 = 0x1e;
// Default server transaction lifetime is 60 seconds. Include queueing in the
// budget, with another 60 seconds for expiry cleanup and the chain to advance.
const APPEND_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);
static ORDINARY_APPENDER: OrdinaryAppender = OrdinaryAppender::new();

const GATE_WARNING_AFTER: std::time::Duration = std::time::Duration::from_secs(1);
const GATE_WARNING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

struct OrdinaryAppender {
    gate: tokio::sync::Mutex<()>,
    waiting: std::sync::atomic::AtomicUsize,
    last_warning: std::sync::Mutex<Option<tokio::time::Instant>>,
}

struct GateWait<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> GateWait<'a> {
    fn new(waiting: &'a std::sync::atomic::AtomicUsize) -> Self {
        waiting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(waiting)
    }
}
impl Drop for GateWait<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl OrdinaryAppender {
    const fn new() -> Self {
        Self {
            gate: tokio::sync::Mutex::const_new(()),
            waiting: std::sync::atomic::AtomicUsize::new(0),
            last_warning: std::sync::Mutex::new(None),
        }
    }

    async fn acquire(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, mongodb::error::Error> {
        if let Ok(guard) = self.gate.try_lock() {
            return Ok(guard);
        }
        let _waiting = GateWait::new(&self.waiting);
        let started = tokio::time::Instant::now();
        let mut next_warning = started + GATE_WARNING_AFTER;
        let acquire = self.gate.lock();
        tokio::pin!(acquire);
        loop {
            tokio::select! {
                biased;
                guard = &mut acquire => return Ok(guard),
                () = tokio::time::sleep_until(deadline) => return Err(append_deadline_error()),
                () = tokio::time::sleep_until(next_warning) => {
                    let now = tokio::time::Instant::now();
                    self.warn_waiter(started, now);
                    next_warning = now + GATE_WARNING_INTERVAL;
                }
            }
        }
    }

    fn warn_waiter(&self, started: tokio::time::Instant, now: tokio::time::Instant) {
        let mut last = self
            .last_warning
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if last.is_some_and(|last| now.saturating_duration_since(last) < GATE_WARNING_INTERVAL) {
            return;
        }
        *last = Some(now);
        drop(last);
        tracing::warn!(
            queue_wait_ms = now.saturating_duration_since(started).as_millis() as u64,
            waiting = self.waiting.load(std::sync::atomic::Ordering::Relaxed),
            "Ordinary audit append is waiting for the process gate"
        );
    }

    async fn append_until(
        &self,
        db: &mongodb::Database,
        entry: AuditLog,
        key: &[u8],
        deadline: tokio::time::Instant,
    ) -> Result<AuditLog, mongodb::error::Error> {
        // Queue before any database work: local waiters never occupy sockets.
        let _guard = self.acquire(deadline).await?;
        append_serialized(db, entry, key, deadline).await
    }
}

fn append_deadline_error() -> mongodb::error::Error {
    mongodb::error::Error::custom("audit chain append deadline exceeded")
}
pub const DEFAULT_VERIFY_LIMIT: i64 = 10_000;
pub const MAX_VERIFY_LIMIT: i64 = 10_000;
const VERIFY_CURSOR_BATCH: u32 = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditChainBreakKind {
    Gap,
    LinkMismatch,
    HashMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditChainBreak {
    pub break_seq: i64,
    pub break_kind: AuditChainBreakKind,
    pub expected: String,
    pub actual: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditChainStatus {
    Ok,
    Broken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditChainVerifyReport {
    pub status: AuditChainStatus,
    pub checked_count: u64,
    pub pre_chain_count: u64,
    pub head_seq: Option<i64>,
    pub head_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub break_info: Option<AuditChainBreak>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_from_seq: Option<i64>,
}

#[derive(Debug, Clone)]
struct ChainTail {
    seq: i64,
    entry_hash: String,
}

#[derive(serde::Deserialize)]
struct AppendTail {
    seq: Option<i64>,
    entry_hash: Option<String>,
}

// Read the predecessor inside the caller's transaction on every attempt.
// Duplicate recovery and verification still need the complete audit entry.
async fn append_tail(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
) -> mongodb::error::Result<Option<AppendTail>> {
    db.collection::<AppendTail>(AUDIT_LOG)
        .find_one(doc! { "seq": { "$exists": true } })
        .sort(doc! { "seq": -1 })
        .projection(doc! { "_id": 0, "seq": 1, "entry_hash": 1 })
        .session(session)
        .await
}

pub fn compute_entry_hash(entry: &AuditLog, key: &[u8]) -> AppResult<String> {
    let canonical = canonical_audit_bytes(entry)?;
    Ok(hmac_sha256_hex(key, &canonical))
}

pub fn prepare_chained_entry(
    entry: &mut AuditLog,
    seq: i64,
    prev_hash: String,
    key: &[u8],
) -> AppResult<()> {
    entry.created_at = truncate_to_bson_millis(entry.created_at);
    entry.seq = Some(seq);
    entry.prev_hash = Some(prev_hash);
    entry.entry_hash = None;
    let entry_hash = compute_entry_hash(entry, key)?;
    entry.entry_hash = Some(entry_hash);
    Ok(())
}

pub async fn append_chained_entry(
    db: &mongodb::Database,
    entry: AuditLog,
    key: &[u8],
) -> Result<AuditLog, mongodb::error::Error> {
    ORDINARY_APPENDER
        .append_until(db, entry, key, tokio::time::Instant::now() + APPEND_BUDGET)
        .await
}

async fn append_serialized(
    db: &mongodb::Database,
    mut entry: AuditLog,
    key: &[u8],
    deadline: tokio::time::Instant,
) -> Result<AuditLog, mongodb::error::Error> {
    let collection = db.collection::<AuditLog>(AUDIT_LOG);
    let mut last_error = None;
    let mut session = db.client().start_session().await?;

    let mut attempt = 0_usize;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(last_error.unwrap_or_else(append_deadline_error));
        }
        attempt = attempt.saturating_add(1);
        // A plain unique insert can hold the socket until another transaction
        // expires, beyond our retry deadline (and strand COMMIT with pool one).
        // Transactional conflicts release it so both the holder and retry clock
        // can progress. Never cancel an in-flight commit to enforce this budget.
        session
            .start_transaction()
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .write_concern(mongodb::options::WriteConcern::majority())
            .await?;
        let attempt_result = async {
            let tail = append_tail(db, &mut session).await?;
            let tail = tail.and_then(|row| {
                Some(ChainTail {
                    seq: row.seq?,
                    entry_hash: row.entry_hash?,
                })
            });
            let (seq, prev_hash) = match tail {
                Some(tail) => (tail.seq + 1, tail.entry_hash),
                None => (1, GENESIS_PREV_HASH.to_owned()),
            };
            prepare_chained_entry(&mut entry, seq, prev_hash, key)
                .map_err(|error| mongodb::error::Error::custom(error.to_string()))?;
            collection.insert_one(&entry).session(&mut session).await?;
            session.commit_transaction().await
        }
        .await;
        if let Err(error) = &attempt_result {
            // An unknown commit may already have published this UUID. Return
            // that uncertainty, never abort/replay it as a definite failure.
            if error.contains_label("UnknownTransactionCommitResult") {
                return Err(error.clone());
            }
            let _ = session.abort_transaction().await;
        }
        match attempt_result {
            Ok(()) => return Ok(entry),
            Err(error)
                if is_duplicate_key_error(&error)
                    || error.contains_label("TransientTransactionError") =>
            {
                if let Some(existing) = collection.find_one(doc! { "_id": &entry.id }).await? {
                    if immutable_entry_matches(&existing, &entry)
                        && existing.seq.is_some()
                        && existing.prev_hash.is_some()
                        && existing.entry_hash.as_ref().is_some_and(|hash| {
                            compute_entry_hash(&existing, key)
                                .is_ok_and(|expected| &expected == hash)
                        })
                    {
                        return Ok(existing);
                    }
                    return Err(mongodb::error::Error::custom(
                        "Audit UUID already exists with different immutable content",
                    ));
                }
                last_error = Some(error);
                let _ = tokio::time::timeout_at(deadline, sleep_before_retry(attempt)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Debug)]
pub(crate) struct AuditHeadCollision;

/// Append alongside a policy mutation. The caller retries the enclosing
/// transaction on conflicts; an audit failure must abort the mutation too.
pub async fn append_chained_entry_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    mut entry: AuditLog,
    key: &[u8],
) -> AppResult<()> {
    let collection = db.collection::<AuditLog>(AUDIT_LOG);
    let tail = append_tail(db, session).await?;
    let (seq, hash) = match tail {
        Some(tail) => (
            tail.seq.unwrap_or(0) + 1,
            tail.entry_hash.unwrap_or_default(),
        ),
        None => (1, GENESIS_PREV_HASH.to_owned()),
    };
    prepare_chained_entry(&mut entry, seq, hash, key)?;
    if let Err(error) = collection.insert_one(entry).session(&mut *session).await {
        if is_duplicate_key_error(&error)
            && error.to_string().contains("index: audit_log_seq_unique ")
        {
            return Err(AppError::DatabaseError(mongodb::error::Error::custom(
                AuditHeadCollision,
            )));
        }
        return Err(error.into());
    }
    Ok(())
}

/// Chain position is assigned on append; every other field belongs to the caller's identity.
pub fn immutable_entry_matches(left: &AuditLog, right: &AuditLog) -> bool {
    left.id == right.id
        && left.user_id == right.user_id
        && left.event_type == right.event_type
        && left.event_data == right.event_data
        && left.ip_address == right.ip_address
        && left.user_agent == right.user_agent
        && left.api_key_id == right.api_key_id
        && left.api_key_name == right.api_key_name
        && left.created_at.timestamp_millis() == right.created_at.timestamp_millis()
}

fn pre_chain_pipeline() -> Vec<mongodb::bson::Document> {
    // The partial index covers null and missing. Subtract the entries that
    // also appear in the unique index on present sequences, at one snapshot.
    vec![
        doc! {"$match":{"seq":null}},
        doc! {"$group":{"_id":null,"n":{"$sum":1_i64}}},
        doc! {"$unionWith":{"coll":AUDIT_LOG,"pipeline":[
            {"$match":{"seq":{"$eq":null,"$exists":true}}},
            {"$group":{"_id":null,"n":{"$sum":-1_i64}}},
        ]}},
        doc! {"$group":{"_id":null,"n":{"$sum":"$n"}}},
    ]
}

async fn count_pre_chain(db: &mongodb::Database) -> AppResult<u64> {
    let result = async {
        db.collection::<AuditLog>(AUDIT_LOG)
            .aggregate(pre_chain_pipeline())
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .await?
            .try_next()
            .await
    }
    .await;
    pre_chain_count_or_rescan(db, result).await
}

async fn pre_chain_count_or_rescan(
    db: &mongodb::Database,
    result: mongodb::error::Result<Option<mongodb::bson::Document>>,
) -> AppResult<u64> {
    match result {
        Ok(None) => Ok(0),
        Ok(Some(row)) => row
            .get_i64("n")
            .ok()
            .and_then(|n| n.try_into().ok())
            .ok_or_else(|| AppError::Internal("Invalid pre-chain audit count".into())),
        // A short history window can expire mid-scan. Count absent fields
        // directly in one read so verification can still run.
        Err(error)
            if matches!(error.kind.as_ref(),
            mongodb::error::ErrorKind::Command(command) if matches!(command.code, 239 | 246)) =>
        {
            Ok(db
                .collection::<AuditLog>(AUDIT_LOG)
                .count_documents(doc! {"seq":{"$eq":null,"$exists":false}})
                .await?)
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn verify_chain(
    db: &mongodb::Database,
    key: &[u8],
    from_seq: Option<i64>,
    to_seq: Option<i64>,
    limit: Option<i64>,
) -> AppResult<AuditChainVerifyReport> {
    verify_chain_in_pass(db, key, from_seq, to_seq, limit, None).await
}

pub(super) async fn verify_chain_in_pass(
    db: &mongodb::Database,
    key: &[u8],
    from_seq: Option<i64>,
    to_seq: Option<i64>,
    limit: Option<i64>,
    pass_count: Option<u64>,
) -> AppResult<AuditChainVerifyReport> {
    let from_seq = from_seq.unwrap_or(1);
    if from_seq < 1 {
        return Err(AppError::ValidationError(
            "from_seq must be greater than or equal to 1".to_string(),
        ));
    }

    if let Some(to_seq) = to_seq
        && to_seq < from_seq
    {
        return Err(AppError::ValidationError(
            "to_seq must be greater than or equal to from_seq".to_string(),
        ));
    }

    let limit = limit.unwrap_or(DEFAULT_VERIFY_LIMIT);
    if !(1..=MAX_VERIFY_LIMIT).contains(&limit) {
        return Err(AppError::ValidationError(format!(
            "limit must be between 1 and {MAX_VERIFY_LIMIT}"
        )));
    }

    let collection = db.collection::<AuditLog>(AUDIT_LOG);
    let pre_chain_count = match pass_count {
        Some(count) => count,
        None => count_pre_chain(db).await?,
    };
    let tail = read_tail(db).await?;
    let head_seq = tail.as_ref().map(|tail| tail.seq);
    let head_hash = tail.map(|tail| tail.entry_hash);

    let mut filter = doc! { "seq": { "$gte": from_seq } };
    if let Some(to_seq) = to_seq {
        filter.insert("seq", doc! { "$gte": from_seq, "$lte": to_seq });
    }

    // Bound driver replies independently of the caller's verification range.
    let mut cursor = collection
        .find(filter)
        .sort(doc! { "seq": 1 })
        .limit(limit)
        .batch_size(VERIFY_CURSOR_BATCH)
        .await?;

    let mut checked_count = 0_u64;
    let mut expected_seq = from_seq;
    let mut expected_prev_hash = if from_seq == 1 {
        GENESIS_PREV_HASH.to_string()
    } else {
        match load_entry_by_seq(db, from_seq - 1).await? {
            Some(previous) => previous.entry_hash.unwrap_or_default(),
            None => {
                return Ok(broken_report(
                    checked_count,
                    pre_chain_count,
                    head_seq,
                    head_hash,
                    AuditChainBreak {
                        break_seq: from_seq,
                        break_kind: AuditChainBreakKind::Gap,
                        expected: (from_seq - 1).to_string(),
                        actual: "missing".to_string(),
                    },
                ));
            }
        }
    };

    while let Some(entry) = cursor.try_next().await? {
        let actual_seq = entry.seq.unwrap_or_default();
        if actual_seq != expected_seq {
            return Ok(broken_report(
                checked_count,
                pre_chain_count,
                head_seq,
                head_hash,
                AuditChainBreak {
                    break_seq: expected_seq,
                    break_kind: AuditChainBreakKind::Gap,
                    expected: expected_seq.to_string(),
                    actual: actual_seq.to_string(),
                },
            ));
        }

        let actual_prev_hash = entry.prev_hash.as_deref().unwrap_or_default();
        if actual_prev_hash != expected_prev_hash {
            return Ok(broken_report(
                checked_count,
                pre_chain_count,
                head_seq,
                head_hash,
                AuditChainBreak {
                    break_seq: expected_seq,
                    break_kind: AuditChainBreakKind::LinkMismatch,
                    expected: expected_prev_hash,
                    actual: actual_prev_hash.to_owned(),
                },
            ));
        }

        let expected_entry_hash = compute_entry_hash(&entry, key)?;
        let actual_entry_hash = entry.entry_hash.unwrap_or_default();
        if actual_entry_hash != expected_entry_hash {
            return Ok(broken_report(
                checked_count,
                pre_chain_count,
                head_seq,
                head_hash,
                AuditChainBreak {
                    break_seq: expected_seq,
                    break_kind: AuditChainBreakKind::HashMismatch,
                    expected: expected_entry_hash,
                    actual: actual_entry_hash,
                },
            ));
        }

        checked_count += 1;
        expected_seq += 1;
        expected_prev_hash = actual_entry_hash;
        // Buffered cursor reads can stay ready for a whole batch. Let requests run between hashes.
        if checked_count.is_multiple_of(8) {
            tokio::task::yield_now().await;
        }
    }

    let next_from_seq = if checked_count == limit as u64
        && to_seq.is_none_or(|to_seq| expected_seq <= to_seq)
        && head_seq.is_some_and(|head_seq| expected_seq <= head_seq)
    {
        Some(expected_seq)
    } else {
        None
    };

    Ok(AuditChainVerifyReport {
        status: AuditChainStatus::Ok,
        checked_count,
        pre_chain_count,
        head_seq,
        head_hash,
        break_info: None,
        next_from_seq,
    })
}

async fn read_tail(db: &mongodb::Database) -> Result<Option<ChainTail>, mongodb::error::Error> {
    let tail = db
        .collection::<AuditLog>(AUDIT_LOG)
        .find(doc! { "seq": { "$exists": true } })
        .sort(doc! { "seq": -1 })
        .limit(1)
        .await?
        .try_next()
        .await?;

    Ok(tail.and_then(|entry| {
        Some(ChainTail {
            seq: entry.seq?,
            entry_hash: entry.entry_hash?,
        })
    }))
}

async fn load_entry_by_seq(
    db: &mongodb::Database,
    seq: i64,
) -> Result<Option<AuditLog>, mongodb::error::Error> {
    db.collection::<AuditLog>(AUDIT_LOG)
        .find_one(doc! { "seq": seq })
        .await
}

fn broken_report(
    checked_count: u64,
    pre_chain_count: u64,
    head_seq: Option<i64>,
    head_hash: Option<String>,
    break_info: AuditChainBreak,
) -> AuditChainVerifyReport {
    AuditChainVerifyReport {
        status: AuditChainStatus::Broken,
        checked_count,
        pre_chain_count,
        head_seq,
        head_hash,
        break_info: Some(break_info),
        next_from_seq: None,
    }
}

fn canonical_audit_bytes(entry: &AuditLog) -> AppResult<Vec<u8>> {
    let seq = entry
        .seq
        .ok_or_else(|| AppError::Internal("audit chain entry missing seq".to_string()))?;
    let prev_hash = entry
        .prev_hash
        .as_deref()
        .ok_or_else(|| AppError::Internal("audit chain entry missing prev_hash".to_string()))?;
    let event_data = entry
        .event_data
        .as_ref()
        .map(canonical_json_string)
        .transpose()?
        .unwrap_or_default();
    let created_at_millis = entry.created_at.timestamp_millis();

    let fields = [
        seq.to_string(),
        prev_hash.to_string(),
        entry.id.clone(),
        entry.user_id.clone().unwrap_or_default(),
        entry.event_type.clone(),
        event_data,
        entry.ip_address.clone().unwrap_or_default(),
        entry.user_agent.clone().unwrap_or_default(),
        entry.api_key_id.clone().unwrap_or_default(),
        entry.api_key_name.clone().unwrap_or_default(),
        created_at_millis.to_string(),
    ];

    Ok(join_record_fields(&fields))
}

fn join_record_fields(fields: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            out.push(RECORD_SEPARATOR);
        }
        out.extend_from_slice(field.as_bytes());
    }
    out
}

fn canonical_json_string(value: &serde_json::Value) -> AppResult<String> {
    serde_json::to_string(&canonical_json_value(value))
        .map_err(|error| AppError::Internal(format!("failed to canonicalize audit JSON: {error}")))
}

fn canonical_json_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical_json_value).collect())
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json_value(value)))
                .collect();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        _ => value.clone(),
    }
}

fn hmac_sha256_hex(key: &[u8], input: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(input);
    hex::encode(mac.finalize().into_bytes())
}

fn truncate_to_bson_millis(ts: DateTime<Utc>) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ts.timestamp_millis())
        .single()
        .expect("timestamp_millis from DateTime<Utc> is valid")
}

fn is_duplicate_key_error(error: &mongodb::error::Error) -> bool {
    matches!(
        error.kind.as_ref(),
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write_error))
            if write_error.code == 11000
    )
}

async fn sleep_before_retry(attempt: usize) {
    let base_ms = 5_u64.saturating_mul(1_u64 << attempt.min(5));
    let jitter_ms = rand::rng().random_range(0..=10);
    tokio::time::sleep(std::time::Duration::from_millis(base_ms + jitter_ms)).await;
}

pub fn derive_audit_chain_hmac_key(
    env_override: Option<&str>,
    encryption_key: Option<&str>,
    jwt_private_key_pem: Option<&[u8]>,
) -> Zeroizing<[u8; 32]> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            match hex::decode(trimmed) {
                Ok(bytes) if bytes.len() == 32 => {
                    let mut out = [0u8; 32];
                    out.copy_from_slice(&bytes);
                    tracing::info!("audit-chain HMAC key loaded from AUDIT_CHAIN_HMAC_KEY");
                    return Zeroizing::new(out);
                }
                _ => {
                    panic!("AUDIT_CHAIN_HMAC_KEY must be 64 hex characters (32 bytes)");
                }
            }
        }
    }

    let jwt_private_key_pem = jwt_private_key_pem.unwrap_or_default();
    if let Some(master) = decode_hmac_seed(encryption_key) {
        tracing::info!("audit-chain HMAC key derived from ENCRYPTION_KEY");
        return crate::crypto::hmac_keys::derive_hmac_key(
            "audit-chain",
            Some(&master),
            jwt_private_key_pem,
        );
    }

    if !jwt_private_key_pem.is_empty() {
        tracing::info!("audit-chain HMAC key derived from JWT private key");
        return crate::crypto::hmac_keys::derive_hmac_key("audit-chain", None, jwt_private_key_pem);
    }

    panic!(
        "audit-chain HMAC key has no source: AUDIT_CHAIN_HMAC_KEY, ENCRYPTION_KEY, \
         and the JWT private key are all missing."
    );
}

fn decode_hmac_seed(encryption_key: Option<&str>) -> Option<Zeroizing<Vec<u8>>> {
    let hex_key = encryption_key?;
    let Ok(master) = hex::decode(hex_key.trim()) else {
        return None;
    };
    if master.len() == 32 {
        Some(Zeroizing::new(master))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use mongodb::bson::{Document, doc};

    fn test_entry(event_data: Option<serde_json::Value>) -> AuditLog {
        AuditLog {
            id: "entry-1".to_string(),
            user_id: Some("user-1".to_string()),
            event_type: "login".to_string(),
            event_data,
            ip_address: Some("127.0.0.1".to_string()),
            user_agent: Some("agent".to_string()),
            api_key_id: None,
            api_key_name: None,
            seq: Some(1),
            prev_hash: Some(GENESIS_PREV_HASH.to_string()),
            entry_hash: None,
            created_at: Utc.timestamp_millis_opt(1_700_000_000_123).unwrap(),
        }
    }

    #[test]
    fn canonical_json_sorts_nested_object_keys() {
        let a = serde_json::json!({
            "b": 2,
            "a": {
                "z": true,
                "m": [ { "y": 1, "x": 2 } ],
            },
        });
        let b = serde_json::json!({
            "a": {
                "m": [ { "x": 2, "y": 1 } ],
                "z": true,
            },
            "b": 2,
        });

        assert_eq!(
            canonical_json_string(&a).expect("canonical a"),
            canonical_json_string(&b).expect("canonical b")
        );
        assert_eq!(
            canonical_json_string(&a).expect("canonical"),
            r#"{"a":{"m":[{"x":2,"y":1}],"z":true},"b":2}"#
        );
    }

    #[test]
    fn canonical_audit_bytes_include_empty_optional_fields_and_millis() {
        let entry = AuditLog {
            user_id: None,
            event_data: None,
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
            ..test_entry(None)
        };

        let bytes = canonical_audit_bytes(&entry).expect("canonical bytes");
        let fields: Vec<&[u8]> = bytes.split(|byte| *byte == RECORD_SEPARATOR).collect();
        assert_eq!(fields.len(), 11);
        assert_eq!(fields[0], b"1");
        assert_eq!(fields[2], b"entry-1");
        assert_eq!(fields[3], b"");
        assert_eq!(fields[5], b"");
        assert_eq!(fields[10], b"1700000000123");
    }

    #[test]
    fn entry_hash_is_stable_for_key_sorted_json() {
        let key = [0x42_u8; 32];
        let mut a = test_entry(Some(serde_json::json!({ "z": 1, "a": 2 })));
        let mut b = test_entry(Some(serde_json::json!({ "a": 2, "z": 1 })));

        prepare_chained_entry(&mut a, 1, GENESIS_PREV_HASH.to_string(), &key).expect("prepare a");
        prepare_chained_entry(&mut b, 1, GENESIS_PREV_HASH.to_string(), &key).expect("prepare b");

        assert_eq!(
            a.entry_hash.as_deref(),
            Some("5f7dc9be4a0b579017007d13a8bfd5f8d552a116fa0267e4c8508c45a2fa19fe")
        );
        assert_eq!(a.entry_hash, b.entry_hash);
        assert_eq!(a.entry_hash.as_deref().expect("hash").len(), 64);
    }

    #[test]
    fn entry_hash_changes_when_event_content_changes() {
        let key = [0x42_u8; 32];
        let mut a = test_entry(Some(serde_json::json!({ "a": 2 })));
        let mut b = test_entry(Some(serde_json::json!({ "a": 3 })));

        prepare_chained_entry(&mut a, 1, GENESIS_PREV_HASH.to_string(), &key).expect("prepare a");
        prepare_chained_entry(&mut b, 1, GENESIS_PREV_HASH.to_string(), &key).expect("prepare b");

        assert_ne!(a.entry_hash, b.entry_hash);
    }

    #[test]
    fn audit_chain_key_prefers_env_override() {
        let override_key = hex::encode([0xAA_u8; 32]);
        let enc = hex::encode([0x55_u8; 32]);
        let jwt = vec![0x33_u8; 512];

        let key = derive_audit_chain_hmac_key(Some(&override_key), Some(&enc), Some(&jwt));
        assert_eq!(key.as_slice(), &[0xAA_u8; 32]);
    }

    #[test]
    fn audit_chain_key_is_domain_separated_from_cli_pairing() {
        let enc = hex::encode([0x55_u8; 32]);
        let jwt = vec![0x33_u8; 512];

        let audit = derive_audit_chain_hmac_key(None, Some(&enc), Some(&jwt));
        let cli = crate::crypto::hmac_keys::derive_hmac_key(
            "cli-pairing",
            Some(&hex::decode(enc).expect("hex")),
            &jwt,
        );
        assert_ne!(audit.as_slice(), cli.as_slice());
    }

    #[tokio::test]
    async fn append_chained_entry_writes_contiguous_chain() {
        let Some(db) = crate::test_utils::connect_test_database("audit_chain_append").await else {
            return;
        };
        crate::db::ensure_indexes(&db).await.expect("indexes");

        let key = [0x77_u8; 32];
        for i in 0..3 {
            let entry = AuditLog {
                id: format!("entry-{i}"),
                user_id: Some("user".to_string()),
                event_type: "test".to_string(),
                event_data: Some(serde_json::json!({ "i": i })),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
                seq: None,
                prev_hash: None,
                entry_hash: None,
                created_at: Utc::now(),
            };
            append_chained_entry(&db, entry, &key)
                .await
                .expect("append");
        }

        let report = verify_chain(&db, &key, None, None, None)
            .await
            .expect("verify");
        assert_eq!(report.status, AuditChainStatus::Ok);
        assert_eq!(report.checked_count, 3);
        assert_eq!(report.head_seq, Some(3));
    }

    #[tokio::test]
    async fn verify_resumes_and_detects_tampering_across_batches() {
        let db = crate::test_utils::connect_test_database("audit_batches")
            .await
            .expect("MongoDB required");
        let collection = db.collection::<AuditLog>(AUDIT_LOG);
        let key = [0x77_u8; 32];
        let limit = i64::from(VERIFY_CURSOR_BATCH) + 1;
        let mut previous = GENESIS_PREV_HASH.to_string();
        let entries = (1..=limit + 1).map(|seq| {
            let mut entry = test_entry(Some(serde_json::json!({ "seq": seq })));
            entry.id = uuid::Uuid::new_v4().to_string();
            prepare_chained_entry(&mut entry, seq, previous.clone(), &key).unwrap();
            previous = entry.entry_hash.clone().unwrap();
            entry
        });
        collection.insert_many(entries).await.unwrap();

        let first = verify_chain(&db, &key, None, None, Some(limit))
            .await
            .expect("first chunk");
        assert_eq!(first.checked_count, limit as u64);
        assert_eq!(first.next_from_seq, Some(limit + 1));
        let second = verify_chain(&db, &key, first.next_from_seq, None, None)
            .await
            .expect("second chunk");
        assert_eq!(second.checked_count, 1);
        assert_eq!(second.next_from_seq, None);

        collection
            .update_one(
                doc! { "seq": limit },
                doc! { "$set": { "event_data": null } },
            )
            .await
            .unwrap();
        let broken = verify_chain(&db, &key, None, None, None).await.unwrap();
        assert_eq!(broken.checked_count, u64::from(VERIFY_CURSOR_BATCH));
        assert_eq!(broken.next_from_seq, None);
        let info = broken.break_info.unwrap();
        assert_eq!(info.break_seq, limit);
        assert_eq!(info.break_kind, AuditChainBreakKind::HashMismatch);
        db.drop().await.expect("drop test database");
    }

    #[tokio::test]
    async fn verify_chain_detects_field_tamper() {
        let Some(db) = crate::test_utils::connect_test_database("audit_chain_tamper").await else {
            return;
        };
        crate::db::ensure_indexes(&db).await.expect("indexes");

        let key = [0x77_u8; 32];
        let entry = AuditLog {
            id: "entry-1".to_string(),
            user_id: Some("user".to_string()),
            event_type: "test".to_string(),
            event_data: Some(serde_json::json!({ "ok": true })),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
            seq: None,
            prev_hash: None,
            entry_hash: None,
            created_at: Utc::now(),
        };
        append_chained_entry(&db, entry, &key)
            .await
            .expect("append");

        db.collection::<Document>(AUDIT_LOG)
            .update_one(
                doc! { "seq": 1 },
                doc! { "$set": { "event_data": { "ok": false } } },
            )
            .await
            .expect("tamper");

        let report = verify_chain(&db, &key, None, None, None)
            .await
            .expect("verify");
        assert_eq!(report.status, AuditChainStatus::Broken);
        let break_info = report.break_info.expect("break");
        assert_eq!(break_info.break_seq, 1);
        assert_eq!(break_info.break_kind, AuditChainBreakKind::HashMismatch);
    }

    #[tokio::test]
    async fn verify_chain_detects_mid_chain_deletion_gap() {
        let Some(db) = crate::test_utils::connect_test_database("audit_chain_gap").await else {
            return;
        };
        crate::db::ensure_indexes(&db).await.expect("indexes");

        let key = [0x77_u8; 32];
        for i in 0..3 {
            let entry = AuditLog {
                id: format!("entry-{i}"),
                user_id: None,
                event_type: "test".to_string(),
                event_data: Some(serde_json::json!({ "i": i })),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
                seq: None,
                prev_hash: None,
                entry_hash: None,
                created_at: Utc::now(),
            };
            append_chained_entry(&db, entry, &key)
                .await
                .expect("append");
        }

        db.collection::<Document>(AUDIT_LOG)
            .delete_one(doc! { "seq": 2 })
            .await
            .expect("delete");

        let report = verify_chain(&db, &key, None, None, None)
            .await
            .expect("verify");
        assert_eq!(report.status, AuditChainStatus::Broken);
        let break_info = report.break_info.expect("break");
        assert_eq!(break_info.break_seq, 2);
        assert_eq!(break_info.break_kind, AuditChainBreakKind::Gap);
    }

    #[tokio::test]
    async fn pre_chain_count_matches_missing_sequences_only() {
        let db =
            crate::test_utils::connect_transaction_test_database("audit_pre_chain_count").await;
        let rows = db.collection::<Document>(AUDIT_LOG);
        assert_eq!(count_pre_chain(&db).await.unwrap(), 0);
        rows.insert_many([
            doc! {},
            doc! {"seq":null},
            doc! {"seq":0_i64},
            doc! {"seq":1_i32},
            doc! {"seq":"legacy"},
            doc! {"seq":[null,2]},
            doc! {"seq":[]},
        ])
        .await
        .unwrap();
        let original = rows
            .count_documents(doc! {"seq":{"$eq":null,"$exists":false}})
            .await
            .unwrap();
        assert_eq!(original, 1);
        assert_eq!(count_pre_chain(&db).await.unwrap(), original);
        rows.insert_one(doc! {}).await.unwrap();
        assert_eq!(count_pre_chain(&db).await.unwrap(), 2);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn pre_chain_count_rescans_only_when_snapshot_history_is_unavailable() {
        let db =
            crate::test_utils::connect_transaction_test_database("audit_pre_chain_rescan").await;
        db.collection::<Document>(AUDIT_LOG)
            .insert_many([doc! {}, doc! {"seq":null}, doc! {"seq":1_i64}])
            .await
            .unwrap();
        for code in [239, 246, 50] {
            let command = mongodb::bson::from_document(doc! {"code":code}).unwrap();
            let error = mongodb::error::ErrorKind::Command(command).into();
            let result = pre_chain_count_or_rescan(&db, Err(error)).await;
            if code == 50 {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), 1);
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn pre_chain_count_reads_only_legacy_keys_and_no_documents() {
        let db = crate::test_utils::connect_transaction_test_database("audit_pre_chain_plan").await;
        let rows = db.collection::<Document>(AUDIT_LOG);
        for (direction, filter) in [(-1, doc! {"seq":null}), (1, doc! {"seq":{"$exists":true}})] {
            rows.create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {"seq":direction})
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(direction == 1)
                            .partial_filter_expression(filter)
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        }
        rows.insert_one(doc! {"seq":null}).await.unwrap();
        for size in [128_i64, 4096] {
            rows.insert_many((size..2 * size).map(|seq| doc! {"seq":seq}))
                .await
                .unwrap();
            rows.insert_many((0..size).map(|_| doc! {})).await.unwrap();
            let plan = db
                .run_command(doc! {"explain":{"aggregate":AUDIT_LOG,
                "pipeline":pre_chain_pipeline(),"cursor":{}},"verbosity":"executionStats"})
                .await
                .unwrap();
            let stages = plan.get_array("stages").unwrap();
            let union = stages
                .iter()
                .filter_map(|s| s.as_document())
                .find_map(|s| s.get_document("$unionWith").ok())
                .unwrap();
            for (stage, limit) in [
                (&stages[0], size + 130),
                (&union.get_array("pipeline").unwrap()[0], 2),
            ] {
                let stats = stage
                    .as_document()
                    .unwrap()
                    .get_document("$cursor")
                    .unwrap()
                    .get_document("executionStats")
                    .unwrap();
                assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 0);
                assert!(i64::from(stats.get_i32("totalKeysExamined").unwrap()) <= limit);
            }
            let expected = rows
                .count_documents(doc! {"seq":{"$exists":false}})
                .await
                .unwrap();
            assert_eq!(count_pre_chain(&db).await.unwrap(), expected);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn verify_chain_counts_pre_chain_rows() {
        let Some(db) = crate::test_utils::connect_test_database("audit_chain_legacy").await else {
            return;
        };
        crate::db::ensure_indexes(&db).await.expect("indexes");

        db.collection::<AuditLog>(AUDIT_LOG)
            .insert_one(AuditLog {
                id: "legacy".to_string(),
                user_id: None,
                event_type: "legacy".to_string(),
                event_data: None,
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
                seq: None,
                prev_hash: None,
                entry_hash: None,
                created_at: Utc::now(),
            })
            .await
            .expect("legacy insert");

        let key = [0x77_u8; 32];
        let report = verify_chain(&db, &key, None, None, None)
            .await
            .expect("verify");
        assert_eq!(report.status, AuditChainStatus::Ok);
        assert_eq!(report.checked_count, 0);
        assert_eq!(report.pre_chain_count, 1);
    }
}

#[cfg(test)]
#[path = "audit_contention_tests.rs"]
mod contention_tests;

#[cfg(test)]
#[path = "audit_queue_warning_tests.rs"]
mod queue_warning_tests;

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use mongodb::IndexModel;
use mongodb::bson::{self, Bson, DateTime, Document, doc};
use mongodb::options::{IndexOptions, ReturnDocument};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

use crate::errors::{AppError, AppResult};
use crate::models::coordination::{
    CoordinationHolder, CoordinationLease, CoordinationSlot, EVENT_DEDUP_COLLECTION_NAME,
    EventDedupRecord, EventDedupState, LEASE_COLLECTION_NAME, RATE_WINDOW_COLLECTION_NAME,
    REPLAY_COLLECTION_NAME, RateWindowRecord, ReplayRecord, SLOT_COLLECTION_NAME,
    TOKEN_BUCKET_COLLECTION_NAME, TokenBucketRecord,
};

pub async fn ensure_indexes(db: &mongodb::Database) -> Result<(), mongodb::error::Error> {
    let leases = db.collection::<Document>(LEASE_COLLECTION_NAME);
    let _ = leases
        .drop_index(format!("{LEASE_COLLECTION_NAME}_expiry_ttl"))
        .await;
    let index = IndexModel::builder()
        .keys(doc! { "expires_at": 1 })
        .options(
            IndexOptions::builder()
                .expire_after(Duration::from_secs(0))
                .partial_filter_expression(doc! { "record_kind": "ephemeral" })
                .build(),
        )
        .build();
    crate::db::ensure_named_index_with_retry(
        &leases,
        &format!("{LEASE_COLLECTION_NAME}_ephemeral_expiry_ttl"),
        index,
        || async {
            leases
                .update_many(
                    doc! {
                        "record_kind": { "$exists": false },
                        "checkpoint": { "$exists": true },
                    },
                    doc! { "$set": { "record_kind": "checkpoint" } },
                )
                .await?;
            leases
                .update_many(
                    doc! { "record_kind": { "$exists": false } },
                    doc! { "$set": { "record_kind": "ephemeral" } },
                )
                .await?;
            Ok(())
        },
    )
    .await?;

    for collection_name in [
        REPLAY_COLLECTION_NAME,
        RATE_WINDOW_COLLECTION_NAME,
        TOKEN_BUCKET_COLLECTION_NAME,
        SLOT_COLLECTION_NAME,
        EVENT_DEDUP_COLLECTION_NAME,
    ] {
        db.collection::<Document>(collection_name)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "expires_at": 1 })
                    .options(
                        IndexOptions::builder()
                            .name(format!("{collection_name}_expiry_ttl"))
                            .expire_after(Duration::from_secs(0))
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }

    db.collection::<Document>(REPLAY_COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "namespace": 1, "key_hash": 1 })
                .options(
                    IndexOptions::builder()
                        .name("coordination_replay_namespace_key_unique".to_string())
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(SLOT_COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "namespace": 1, "scope_hash": 1, "slot": 1 })
                .options(
                    IndexOptions::builder()
                        .name("coordination_slot_identity_unique".to_string())
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(EVENT_DEDUP_COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "namespace": 1, "scope_hash": 1, "event_hash": 1 })
                .options(
                    IndexOptions::builder()
                        .name("event_dedup_identity_unique".to_string())
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

// MongoDB starts the TTL during the write. Count from dispatch and reserve
// a small margin for timer granularity and scheduling.
pub(crate) fn lease_deadline(started: Instant, ttl: Duration) -> Instant {
    started + (ttl - (ttl / 10).min(Duration::from_millis(100)))
}

pub(crate) async fn within_lease<T>(
    deadline: Instant,
    future: impl Future<Output = T>,
) -> Option<T> {
    if Instant::now() >= deadline {
        return None;
    }
    let reply = timeout_at(deadline, future).await.ok()?;
    // Tokio can poll a ready reply before checking the timeout.
    (Instant::now() < deadline).then_some(reply)
}

#[derive(Debug, Clone)]
pub struct LeaseToken {
    pub name: String,
    pub holder: CoordinationHolder,
    pub lease_id: String,
    pub(crate) dispatched_at: Instant,
}

#[derive(Debug, Clone)]
pub struct ClusterLeaseRuntime {
    pub holder: CoordinationHolder,
    pub ttl: Duration,
    pub renew_interval: Duration,
    #[cfg(test)]
    contender_observed: Option<std::sync::Arc<tokio::sync::Notify>>,
}

impl ClusterLeaseRuntime {
    pub fn new(holder: CoordinationHolder, ttl: Duration, renew_interval: Duration) -> Self {
        Self {
            holder,
            ttl,
            renew_interval,
            #[cfg(test)]
            contender_observed: None,
        }
    }

    #[cfg(test)]
    pub fn with_contender_observer(
        mut self,
        observer: std::sync::Arc<tokio::sync::Notify>,
    ) -> Self {
        self.contender_observed = Some(observer);
        self
    }

    pub(crate) fn notify_contender_observed(&self) {
        #[cfg(test)]
        if let Some(observer) = &self.contender_observed {
            observer.notify_one();
        }
    }

    pub async fn acquire(
        &self,
        db: &mongodb::Database,
        name: &str,
    ) -> AppResult<Option<LeaseToken>> {
        LeaseStore::acquire(db, name, &self.holder, self.ttl).await
    }

    /// Request-time leases (notably OAuth refresh) still use `acquire`.
    pub async fn acquire_background(
        &self,
        db: &mongodb::Database,
        name: &str,
        shutdown: &super::shutdown::Runtime,
    ) -> AppResult<Option<LeaseToken>> {
        let Some(_claim) = shutdown.background() else {
            return Ok(None);
        };
        self.acquire(db, name).await
    }

    pub fn contender_wait(&self) -> Duration {
        self.renew_interval / 10
    }

    /// Poll `operation` and lease renewal together. Returning `None` means
    /// ownership could no longer be proven. Dropping a borrowed operation
    /// leaves its caller responsible for finishing the current unit.
    pub async fn run_while_renewed<T, F>(
        &self,
        db: &mongodb::Database,
        token: &LeaseToken,
        operation: F,
    ) -> Option<T>
    where
        F: Future<Output = T>,
    {
        Box::pin(self.run_with_renewal(token, operation, || LeaseStore::renew(db, token, self.ttl)))
            .await
    }

    async fn run_with_renewal<T, R>(
        &self,
        token: &LeaseToken,
        operation: impl Future<Output = T>,
        mut renew: impl FnMut() -> R,
    ) -> Option<T>
    where
        R: Future<Output = AppResult<bool>>,
    {
        let renewal = async {
            let mut deadline = lease_deadline(token.dispatched_at, self.ttl);
            if Instant::now() >= deadline {
                return;
            }
            let mut ticks = tokio::time::interval_at(
                token.dispatched_at + self.renew_interval,
                self.renew_interval,
            );
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                if within_lease(deadline, ticks.tick()).await.is_none() {
                    return;
                }
                let started = Instant::now();
                match within_lease(deadline, renew()).await {
                    Some(Ok(true)) => deadline = lease_deadline(started, self.ttl),
                    Some(Err(error)) => {
                        tracing::warn!(lease_name = %token.name, error = %error, "Lease renewal failed; cancelling fenced operation");
                        return;
                    }
                    _ => return,
                }
            }
        };
        // A pending operation may be ahead of renewal on the same FIFO lock.
        // Poll both throughout the write. Observed loss wins a tie with success.
        tokio::pin!(renewal, operation);
        tokio::select! {
            biased;
            () = &mut renewal => None,
            result = &mut operation => Some(result),
        }
    }
}

static CLUSTER_LEASE_RUNTIME: OnceLock<ClusterLeaseRuntime> = OnceLock::new();

pub fn initialize_cluster_lease_runtime(runtime: ClusterLeaseRuntime) {
    CLUSTER_LEASE_RUNTIME
        .set(runtime)
        .expect("cluster lease runtime initialized more than once");
}

pub fn cluster_lease_runtime() -> &'static ClusterLeaseRuntime {
    #[cfg(not(test))]
    {
        CLUSTER_LEASE_RUNTIME
            .get()
            .expect("cluster lease runtime must be initialized before background work starts")
    }
    #[cfg(test)]
    {
        CLUSTER_LEASE_RUNTIME.get_or_init(|| {
            ClusterLeaseRuntime::new(
                CoordinationHolder {
                    instance_id: "test-instance".to_string(),
                    generation_id: uuid::Uuid::new_v4().to_string(),
                },
                Duration::from_secs(30),
                Duration::from_secs(10),
            )
        })
    }
}

pub struct LeaseStore;

impl LeaseStore {
    pub async fn acquire(
        db: &mongodb::Database,
        name: &str,
        holder: &CoordinationHolder,
        ttl: Duration,
    ) -> AppResult<Option<LeaseToken>> {
        Ok(Self::acquire_with_checkpoint(db, name, holder, ttl)
            .await?
            .map(|(token, _)| token))
    }

    /// Return the checkpoint from the acquisition's existing post-image. A
    /// supervisor can resume durable status without another database read.
    pub(crate) async fn acquire_with_checkpoint(
        db: &mongodb::Database,
        name: &str,
        holder: &CoordinationHolder,
        ttl: Duration,
    ) -> AppResult<Option<(LeaseToken, Option<Bson>)>> {
        let ttl_ms = duration_millis(ttl, "lease TTL")?;
        let lease_id = uuid::Uuid::new_v4().to_string();
        let holder_bson = bson::to_bson(holder).map_err(|error| {
            AppError::Internal(format!("Failed to encode lease holder: {error}"))
        })?;
        let update = vec![
            doc! {
                "$set": {
                    "__claimable": {
                        "$lte": [
                            { "$ifNull": ["$expires_at", DateTime::from_millis(0)] },
                            "$$NOW",
                        ]
                    },
                }
            },
            doc! {
                "$set": {
                    "holder": { "$cond": ["$__claimable", holder_bson, "$holder"] },
                    "lease_id": { "$cond": ["$__claimable", &lease_id, "$lease_id"] },
                    "record_kind": {
                        "$cond": [
                            "$__claimable",
                            { "$ifNull": ["$record_kind", "ephemeral"] },
                            "$record_kind",
                        ]
                    },
                    "acquired_at": {
                        "$cond": ["$__claimable", "$$NOW", "$acquired_at"]
                    },
                    "updated_at": { "$cond": ["$__claimable", "$$NOW", "$updated_at"] },
                    "expires_at": {
                        "$cond": ["$__claimable", date_add_now(ttl_ms), "$expires_at"]
                    },
                }
            },
            doc! { "$unset": "__claimable" },
        ];
        let dispatched_at = Instant::now();
        let result = db
            .collection::<CoordinationLease>(LEASE_COLLECTION_NAME)
            .find_one_and_update(doc! { "_id": name }, update)
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await;

        match result {
            Ok(Some(record)) if record.lease_id == lease_id => Ok(Some((
                LeaseToken {
                    name: name.to_string(),
                    holder: holder.clone(),
                    lease_id,
                    dispatched_at,
                },
                record.checkpoint,
            ))),
            Ok(Some(_)) => Ok(None),
            Ok(None) => Err(AppError::Internal(
                "Lease acquisition returned no record".to_string(),
            )),
            Err(error) if is_duplicate_key_error(&error) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn renew(
        db: &mongodb::Database,
        token: &LeaseToken,
        ttl: Duration,
    ) -> AppResult<bool> {
        let ttl_ms = duration_millis(ttl, "lease TTL")?;
        let result = db
            .collection::<CoordinationLease>(LEASE_COLLECTION_NAME)
            .update_one(
                active_lease_filter(&token.name, &token.holder, &token.lease_id),
                renewal_update(ttl_ms),
            )
            .await?;
        // Acquisition and renewal can share the same MongoDB millisecond.
        Ok(result.matched_count == 1)
    }

    pub async fn release(db: &mongodb::Database, token: &LeaseToken) -> AppResult<bool> {
        let mut without_checkpoint =
            exact_lease_filter(&token.name, &token.holder, &token.lease_id);
        without_checkpoint.insert("checkpoint", doc! { "$exists": false });
        let deleted = db
            .collection::<CoordinationLease>(LEASE_COLLECTION_NAME)
            .delete_one(without_checkpoint)
            .await?;
        if deleted.deleted_count == 1 {
            super::shutdown::process().record_release("cluster", 1);
            return Ok(true);
        }

        let mut with_checkpoint = exact_lease_filter(&token.name, &token.holder, &token.lease_id);
        with_checkpoint.insert("checkpoint", doc! { "$exists": true });
        let released = db
            .collection::<CoordinationLease>(LEASE_COLLECTION_NAME)
            .update_one(
                with_checkpoint,
                doc! { "$set": {
                    "updated_at": bson::DateTime::now(),
                    "expires_at": bson::DateTime::from_millis(0),
                }},
            )
            .await?;
        super::shutdown::process().record_release("cluster", released.modified_count);
        Ok(released.modified_count == 1)
    }

    pub async fn load_checkpoint(
        db: &mongodb::Database,
        token: &LeaseToken,
    ) -> AppResult<Option<Bson>> {
        let record = db
            .collection::<CoordinationLease>(LEASE_COLLECTION_NAME)
            .find_one(active_lease_filter(
                &token.name,
                &token.holder,
                &token.lease_id,
            ))
            .await?;
        Ok(record.and_then(|lease| lease.checkpoint))
    }

    pub async fn store_checkpoint(
        db: &mongodb::Database,
        token: &LeaseToken,
        checkpoint: Bson,
    ) -> AppResult<bool> {
        let now = DateTime::now();
        #[cfg(test)]
        let now = TEST_LEASE_WRITE_AT.try_with(|at| *at).unwrap_or(now);
        let result = db
            .collection::<CoordinationLease>(LEASE_COLLECTION_NAME)
            .update_one(
                active_lease_filter(&token.name, &token.holder, &token.lease_id),
                doc! { "$set": {
                    "checkpoint": checkpoint,
                    "record_kind": "checkpoint",
                    "updated_at": now,
                }},
            )
            .await?;
        // Rewriting an identical checkpoint still confirms the live holder.
        Ok(result.matched_count == 1)
    }
}

pub struct ReplayStore;

impl ReplayStore {
    pub async fn claim(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        ttl: Duration,
    ) -> AppResult<bool> {
        let ttl_ms = duration_millis(ttl, "replay TTL")?;
        let claim_id = uuid::Uuid::new_v4().to_string();
        let key_hash = hash_parts(&[key]);
        let id = hash_parts(&[namespace, key]);
        let update = vec![doc! {
            "$set": {
                "namespace": { "$ifNull": ["$namespace", namespace] },
                "key_hash": { "$ifNull": ["$key_hash", &key_hash] },
                "claim_id": { "$ifNull": ["$claim_id", &claim_id] },
                "created_at": { "$ifNull": ["$created_at", "$$NOW"] },
                "expires_at": { "$ifNull": ["$expires_at", date_add_now(ttl_ms)] },
            }
        }];
        let result = db
            .collection::<ReplayRecord>(REPLAY_COLLECTION_NAME)
            .find_one_and_update(doc! { "_id": &id }, update)
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await;
        match result {
            Ok(Some(record)) => Ok(record.claim_id == claim_id),
            Ok(None) => Err(AppError::Internal(
                "Replay claim returned no record".to_string(),
            )),
            Err(error) if is_duplicate_key_error(&error) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RateAdmission {
    pub allowed: bool,
    pub remaining: u64,
    pub reset_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub struct RateWindowStore;

impl RateWindowStore {
    /// Refund only the exact fixed window originally reserved. The consumed
    /// reservation token is owned by the caller, so it cannot refund twice.
    pub(crate) async fn refund(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        reset_at: chrono::DateTime<chrono::Utc>,
        window: Duration,
    ) -> AppResult<()> {
        let window_ms = duration_millis(window, "rate window")?;
        let start = reset_at - chrono::Duration::milliseconds(window_ms);
        db.collection::<Document>(RATE_WINDOW_COLLECTION_NAME).update_one(
            doc! {"_id": hash_parts(&[namespace, key]), "window_start": DateTime::from_chrono(start), "count": {"$gt": 0}},
            doc! {"$inc": {"count": -1_i64}},
        ).await?;
        Ok(())
    }

    /// A read-only shortcut; callers must still claim capacity with admit.
    pub async fn is_exhausted(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        limit: u64,
        window: Duration,
    ) -> AppResult<bool> {
        let window_ms = duration_millis(window, "rate window")?;
        let limit = i64::try_from(limit)
            .map_err(|_| AppError::Internal("Rate limit out of range".into()))?;
        if limit == 0 {
            return Ok(true);
        }
        Ok(db
            .collection::<Document>(RATE_WINDOW_COLLECTION_NAME)
            .find_one(
                doc! {"_id": hash_parts(&[namespace, key]), "$expr": {"$and": [
                    {"$eq": ["$window_start", rate_window_start(window_ms)]},
                    {"$gte": ["$count", limit]},
                ]}},
            )
            .projection(doc! {"_id": 1})
            .await?
            .is_some())
    }

    /// Couple admission to a caller's reservation transaction. A failed
    /// reservation consumes no rate budget and Mongo retries remain atomic.
    pub(crate) async fn admit_in_session(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        limit: u64,
        window: Duration,
        session: &mut mongodb::ClientSession,
    ) -> AppResult<bool> {
        let window_ms = duration_millis(window, "rate window")?;
        let limit = i64::try_from(limit)
            .map_err(|_| AppError::Internal("Rate limit out of range".into()))?;
        let admission_id = uuid::Uuid::new_v4().to_string();
        let record = db
            .collection::<RateWindowRecord>(RATE_WINDOW_COLLECTION_NAME)
            .find_one_and_update(
                doc! {"_id": hash_parts(&[namespace, key])},
                rate_window_pipeline(
                    namespace,
                    &hash_parts(&[key]),
                    &admission_id,
                    limit,
                    window_ms,
                ),
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .session(session)
            .await?;
        Ok(record.is_some_and(|r| r.last_admission_id.as_deref() == Some(&admission_id)))
    }

    pub async fn admit(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        limit: u64,
        window: Duration,
    ) -> AppResult<RateAdmission> {
        let window_ms = duration_millis(window, "rate window")?;
        let limit = i64::try_from(limit).map_err(|_| {
            AppError::Internal("Rate limit exceeds MongoDB integer range".to_string())
        })?;
        let admission_id = uuid::Uuid::new_v4().to_string();
        let id = hash_parts(&[namespace, key]);
        let key_hash = hash_parts(&[key]);
        let update = rate_window_pipeline(namespace, &key_hash, &admission_id, limit, window_ms);
        let record = db
            .collection::<RateWindowRecord>(RATE_WINDOW_COLLECTION_NAME)
            .find_one_and_update(doc! { "_id": &id }, update)
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await?
            .ok_or_else(|| {
                AppError::Internal("Rate-window update returned no record".to_string())
            })?;
        let allowed = record.last_admission_id.as_deref() == Some(admission_id.as_str());
        let remaining = if allowed {
            u64::try_from((limit - record.count).max(0)).unwrap_or(0)
        } else {
            0
        };
        let reset_at = record.window_start + chrono::Duration::milliseconds(window_ms);
        Ok(RateAdmission {
            allowed,
            remaining,
            reset_at,
            updated_at: record.updated_at,
        })
    }
}

const TOKEN_SCALE: i64 = 60_000;

pub struct TokenBucketStore;

impl TokenBucketStore {
    pub async fn admit(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        rate_per_second: u32,
        burst: u32,
    ) -> AppResult<RateAdmission> {
        Self::admit_over_period(
            db,
            namespace,
            key,
            rate_per_second,
            Duration::from_secs(1),
            burst,
        )
        .await
    }

    pub async fn admit_over_period(
        db: &mongodb::Database,
        namespace: &str,
        key: &str,
        refill_tokens: u32,
        refill_period: Duration,
        burst: u32,
    ) -> AppResult<RateAdmission> {
        if refill_tokens == 0 || burst == 0 {
            let now = chrono::Utc::now();
            return Ok(RateAdmission {
                allowed: false,
                remaining: 0,
                reset_at: now,
                updated_at: now,
            });
        }
        let period_ms = duration_millis(refill_period, "token refill period")?;
        let refill_units_per_ms = i64::from(refill_tokens)
            .checked_mul(TOKEN_SCALE)
            .ok_or_else(|| AppError::Internal("Token-bucket refill overflow".to_string()))?
            .checked_div(period_ms)
            .filter(|value| *value > 0)
            .ok_or_else(|| {
                AppError::Internal("Token-bucket refill precision is too small".to_string())
            })?;
        let capacity = i64::from(burst)
            .checked_mul(TOKEN_SCALE)
            .ok_or_else(|| AppError::Internal("Token-bucket capacity overflow".to_string()))?;
        let admission_id = uuid::Uuid::new_v4().to_string();
        let id = hash_parts(&[namespace, key]);
        let key_hash = hash_parts(&[key]);
        let refill_ms = capacity
            .saturating_add(refill_units_per_ms - 1)
            .saturating_div(refill_units_per_ms);
        let retention_ms = refill_ms.max(1_000).saturating_mul(2);
        let update = token_bucket_pipeline(
            namespace,
            &key_hash,
            &admission_id,
            refill_units_per_ms,
            capacity,
            retention_ms,
        );
        let record = db
            .collection::<TokenBucketRecord>(TOKEN_BUCKET_COLLECTION_NAME)
            .find_one_and_update(doc! { "_id": &id }, update)
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await?
            .ok_or_else(|| {
                AppError::Internal("Token-bucket update returned no record".to_string())
            })?;
        let allowed = record.last_admission_id.as_deref() == Some(admission_id.as_str());
        let remaining = if allowed {
            u64::try_from(record.tokens_millis.max(0) / TOKEN_SCALE).unwrap_or(0)
        } else {
            0
        };
        let missing = capacity.saturating_sub(record.tokens_millis.max(0));
        let reset_ms = missing
            .saturating_add(refill_units_per_ms - 1)
            .saturating_div(refill_units_per_ms);
        Ok(RateAdmission {
            allowed,
            remaining,
            reset_at: record.last_refill_at + chrono::Duration::milliseconds(reset_ms),
            updated_at: record.updated_at,
        })
    }
}

pub use crate::models::coordination::SlotToken;

/// Local dispatch time bounds the confirmed TTL. Only the fence token travels between replicas.
#[derive(Debug, Clone)]
pub struct SlotGrant {
    pub token: SlotToken,
    pub dispatched_at: tokio::time::Instant,
}

pub struct SlotStore;

impl SlotStore {
    pub async fn acquire(
        db: &mongodb::Database,
        namespace: &str,
        scope: &str,
        limit: u32,
        holder: &CoordinationHolder,
        ttl: Duration,
    ) -> AppResult<Option<SlotGrant>> {
        if limit == 0 {
            return Ok(None);
        }
        let ttl_ms = duration_millis(ttl, "slot TTL")?;
        // Time-ordered so claims made in the same millisecond keep their order
        // (`is_oldest_live`); otherwise opaque.
        let lease_id = uuid::Uuid::now_v7().to_string();
        let scope_hash = hash_parts(&[scope]);
        let holder_bson = bson::to_bson(holder).map_err(|error| {
            AppError::Internal(format!("Failed to encode slot holder: {error}"))
        })?;
        let start = slot_start(&lease_id, limit);

        for offset in 0..limit {
            let slot = (start + offset) % limit;
            let id = hash_parts(&[namespace, scope, &slot.to_string()]);
            let update = vec![
                claimable_stage(),
                doc! {
                    "$set": {
                        "namespace": { "$cond": ["$__claimable", namespace, "$namespace"] },
                        "scope_hash": {
                            "$cond": ["$__claimable", &scope_hash, "$scope_hash"]
                        },
                        "slot": { "$cond": ["$__claimable", i64::from(slot), "$slot"] },
                        "order_id": { "$cond": ["$__claimable", &lease_id, "$order_id"] },
                        "holder": {
                            "$cond": ["$__claimable", holder_bson.clone(), "$holder"]
                        },
                        "lease_id": {
                            "$cond": ["$__claimable", &lease_id, "$lease_id"]
                        },
                        "acquired_at": {
                            "$cond": ["$__claimable", "$$NOW", "$acquired_at"]
                        },
                        "updated_at": {
                            "$cond": ["$__claimable", "$$NOW", "$updated_at"]
                        },
                        "expires_at": {
                            "$cond": ["$__claimable", date_add_now(ttl_ms), "$expires_at"]
                        },
                    }
                },
                doc! { "$unset": "__claimable" },
            ];
            let dispatched_at = tokio::time::Instant::now();
            let result = db
                .collection::<CoordinationSlot>(SLOT_COLLECTION_NAME)
                .find_one_and_update(doc! { "_id": &id }, update)
                .upsert(true)
                .return_document(ReturnDocument::After)
                .await;
            match result {
                Ok(Some(record)) if record.lease_id == lease_id => {
                    let token = SlotToken {
                        id,
                        namespace: namespace.to_string(),
                        scope_hash,
                        slot,
                        holder: holder.clone(),
                        acquired_at: record.acquired_at,
                        order_id: lease_id.clone(),
                        lease_id,
                    };
                    return Ok(Some(SlotGrant {
                        token,
                        dispatched_at,
                    }));
                }
                Ok(Some(_)) => continue,
                Ok(None) => {
                    return Err(AppError::Internal(
                        "Slot acquisition returned no record".to_string(),
                    ));
                }
                Err(error) if is_duplicate_key_error(&error) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }

    pub async fn renew(
        db: &mongodb::Database,
        token: &SlotToken,
        ttl: Duration,
    ) -> AppResult<bool> {
        let ttl_ms = duration_millis(ttl, "slot TTL")?;
        let result = db
            .collection::<CoordinationSlot>(SLOT_COLLECTION_NAME)
            .update_one(
                active_lease_filter(&token.id, &token.holder, &token.lease_id),
                vec![doc! {
                    "$set": {
                        "updated_at": "$$NOW",
                        "expires_at": date_add_now(ttl_ms),
                    }
                }],
            )
            .await?;
        Ok(result.matched_count == 1)
    }

    pub async fn release(db: &mongodb::Database, token: &SlotToken) -> AppResult<bool> {
        let result = db
            .collection::<CoordinationSlot>(SLOT_COLLECTION_NAME)
            .delete_one(exact_lease_filter(
                &token.id,
                &token.holder,
                &token.lease_id,
            ))
            .await?;
        super::shutdown::process().record_release("capacity_slots", result.deleted_count);
        Ok(result.deleted_count == 1)
    }

    /// Whether any unexpired slot of `namespace` is held for `scope`.
    pub async fn any_live(db: &mongodb::Database, namespace: &str, scope: &str) -> AppResult<bool> {
        Ok(db
            .collection::<Document>(SLOT_COLLECTION_NAME)
            .find_one(live_slot_filter(namespace, &hash_parts(&[scope])))
            .projection(doc! { "_id": 1 })
            .await?
            .is_some())
    }

    /// Whether `token` is the longest-held unexpired slot of its namespace
    /// and scope, so slots can be granted in the order they were taken.
    /// Same-millisecond claims are ordered by their time-ordered lease IDs.
    pub async fn is_oldest_live(db: &mongodb::Database, token: &SlotToken) -> AppResult<bool> {
        use futures::TryStreamExt;
        let oldest = db.collection::<Document>(SLOT_COLLECTION_NAME).aggregate([
            doc! {"$match": live_slot_filter(&token.namespace, &token.scope_hash)},
            doc! {"$project": {"acquired_at":1,"lease_id":1,"order_id":{"$ifNull":["$order_id","$lease_id"]}}},
            doc! {"$sort":{"acquired_at":1,"order_id":1}}, doc! {"$limit":1},
        ]).await?.try_next().await?;
        Ok(oldest.is_some_and(|row| row.get_str("lease_id") == Ok(token.lease_id.as_str())))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn transfer(
        db: &mongodb::Database,
        session: &mut mongodb::ClientSession,
        token: &SlotToken,
        namespace: &str,
        scope: &str,
        holder: &CoordinationHolder,
        ttl: Duration,
        limit: u32,
    ) -> AppResult<Option<SlotGrant>> {
        if token.namespace != namespace
            || token.scope_hash != hash_parts(&[scope])
            || token.id != hash_parts(&[namespace, scope, &token.slot.to_string()])
        {
            return Err(AppError::AssistantTurnRequired);
        }
        let mut next = token.clone();
        next.holder = holder.clone();
        next.lease_id = uuid::Uuid::now_v7().to_string();
        let slots = db.collection::<Document>(SLOT_COLLECTION_NAME);
        let update = doc! {"holder":bson::to_bson(holder).map_err(|error| AppError::Internal(error.to_string()))?,
        "namespace":namespace,"scope_hash":&token.scope_hash,"lease_id":&next.lease_id,"order_id":&next.order_id,
        "acquired_at":DateTime::from_chrono(token.acquired_at),"updated_at":"$$NOW","expires_at":date_add_now(duration_millis(ttl,"slot TTL")?)};
        for slot in std::iter::once(token.slot).chain((0..limit).filter(|slot| *slot != token.slot))
        {
            let id = hash_parts(&[namespace, scope, &slot.to_string()]);
            let current = slots
                .find_one(doc! {"_id":&id})
                .session(&mut *session)
                .await?;
            let mut filter = doc! {"_id":&id};
            if let Some(current) = &current {
                if slot == token.slot && current.get_str("lease_id") == Ok(token.lease_id.as_str())
                {
                    filter = exact_lease_filter(&id, &token.holder, &token.lease_id);
                } else if slot >= limit {
                    continue;
                } else {
                    filter.insert("$expr", doc! {"$lte":["$expires_at","$$NOW"]});
                }
            } else if slot >= limit {
                continue;
            }
            let mut values = update.clone();
            values.insert("slot", i64::from(slot));
            let dispatched_at = tokio::time::Instant::now();
            let saved = slots
                .update_one(filter, vec![doc! {"$set":values}])
                .session(&mut *session)
                .upsert(current.is_none())
                .await?;
            if saved.matched_count == 1 || saved.upserted_id.is_some() {
                next.id = id;
                next.slot = slot;
                return Ok(Some(SlotGrant {
                    token: next,
                    dispatched_at,
                }));
            }
        }
        Ok(None)
    }
}

fn live_slot_filter(namespace: &str, scope_hash: &str) -> Document {
    doc! {
        "namespace": namespace,
        "scope_hash": scope_hash,
        "$expr": { "$gt": ["$expires_at", "$$NOW"] },
    }
}

#[derive(Debug, Clone)]
pub struct EventDedupClaim {
    pub id: String,
    pub claim_id: String,
}

#[derive(Debug, Clone)]
pub enum EventDedupClaimResult {
    Claimed(EventDedupClaim),
    Duplicate,
}

pub struct EventDedupStore;

impl EventDedupStore {
    /// A live claim must not be acknowledged as delivered by retry-aware ingress.
    pub async fn is_committed(
        db: &mongodb::Database,
        namespace: &str,
        scope: &str,
        event_id: &str,
    ) -> AppResult<bool> {
        Ok(db
            .collection::<EventDedupRecord>(EVENT_DEDUP_COLLECTION_NAME)
            .find_one(doc! {
                "_id": hash_parts(&[namespace, scope, event_id]),
                "state": event_state(EventDedupState::Committed),
                "$expr": { "$gt": ["$expires_at", "$$NOW"] },
            })
            .await?
            .is_some())
    }

    pub async fn claim(
        db: &mongodb::Database,
        namespace: &str,
        scope: &str,
        event_id: &str,
        ttl: Duration,
    ) -> AppResult<EventDedupClaimResult> {
        let ttl_ms = duration_millis(ttl, "event claim TTL")?;
        let id = hash_parts(&[namespace, scope, event_id]);
        let claim_id = uuid::Uuid::new_v4().to_string();
        let update = vec![
            claimable_stage(),
            doc! {
                "$set": {
                    "namespace": { "$cond": ["$__claimable", namespace, "$namespace"] },
                    "scope_hash": {
                        "$cond": ["$__claimable", hash_parts(&[scope]), "$scope_hash"]
                    },
                    "event_hash": {
                        "$cond": ["$__claimable", hash_parts(&[event_id]), "$event_hash"]
                    },
                    "state": { "$cond": ["$__claimable", "claimed", "$state"] },
                    "claim_id": { "$cond": ["$__claimable", &claim_id, "$claim_id"] },
                    "created_at": {
                        "$cond": ["$__claimable", "$$NOW", "$created_at"]
                    },
                    "updated_at": {
                        "$cond": ["$__claimable", "$$NOW", "$updated_at"]
                    },
                    "expires_at": {
                        "$cond": ["$__claimable", date_add_now(ttl_ms), "$expires_at"]
                    },
                }
            },
            doc! { "$unset": "__claimable" },
        ];
        let result = db
            .collection::<EventDedupRecord>(EVENT_DEDUP_COLLECTION_NAME)
            .find_one_and_update(doc! { "_id": &id }, update)
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await;
        match result {
            Ok(Some(record)) if record.claim_id == claim_id => {
                Ok(EventDedupClaimResult::Claimed(EventDedupClaim {
                    id,
                    claim_id,
                }))
            }
            Ok(Some(_)) => Ok(EventDedupClaimResult::Duplicate),
            Ok(None) => Err(AppError::Internal(
                "Event dedup claim returned no record".to_string(),
            )),
            Err(error) if is_duplicate_key_error(&error) => Ok(EventDedupClaimResult::Duplicate),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn renew(
        db: &mongodb::Database,
        claim: &EventDedupClaim,
        ttl: Duration,
    ) -> AppResult<bool> {
        let ttl_ms = duration_millis(ttl, "event claim TTL")?;
        let result = db
            .collection::<EventDedupRecord>(EVENT_DEDUP_COLLECTION_NAME)
            .update_one(
                doc! {
                    "_id": &claim.id,
                    "claim_id": &claim.claim_id,
                    "state": event_state(EventDedupState::Claimed),
                    "$expr": { "$gt": ["$expires_at", "$$NOW"] },
                },
                renewal_update(ttl_ms),
            )
            .await?;
        Ok(result.matched_count == 1)
    }

    pub async fn commit(
        db: &mongodb::Database,
        claim: &EventDedupClaim,
        ttl: Duration,
    ) -> AppResult<bool> {
        let ttl_ms = duration_millis(ttl, "event dedup TTL")?;
        let result = db
            .collection::<EventDedupRecord>(EVENT_DEDUP_COLLECTION_NAME)
            .update_one(
                doc! {
                    "_id": &claim.id,
                    "claim_id": &claim.claim_id,
                    "state": event_state(EventDedupState::Claimed),
                    "$expr": { "$gt": ["$expires_at", "$$NOW"] },
                },
                vec![doc! {
                    "$set": {
                        "state": event_state(EventDedupState::Committed),
                        "updated_at": "$$NOW",
                        "expires_at": date_add_now(ttl_ms),
                    }
                }],
            )
            .await?;
        Ok(result.modified_count == 1)
    }

    pub async fn release(db: &mongodb::Database, claim: &EventDedupClaim) -> AppResult<bool> {
        let result = db
            .collection::<EventDedupRecord>(EVENT_DEDUP_COLLECTION_NAME)
            .delete_one(doc! {
                "_id": &claim.id,
                "claim_id": &claim.claim_id,
                "state": event_state(EventDedupState::Claimed),
            })
            .await?;
        Ok(result.deleted_count == 1)
    }
}

fn duration_millis(duration: Duration, name: &str) -> AppResult<i64> {
    let millis = i64::try_from(duration.as_millis())
        .map_err(|_| AppError::Internal(format!("{name} exceeds MongoDB duration range")))?;
    if millis <= 0 {
        return Err(AppError::Internal(format!("{name} must be positive")));
    }
    Ok(millis)
}

fn hash_parts(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    hex::encode(digest.finalize())
}

// Pin only the values written by the test. Expiry predicates always use server time.
#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_LEASE_WRITE_AT: DateTime;
}

fn renewal_update(ttl_ms: i64) -> Vec<Document> {
    let now = Bson::String("$$NOW".into());
    #[cfg(test)]
    let now = TEST_LEASE_WRITE_AT
        .try_with(|at| Bson::DateTime(*at))
        .unwrap_or(now);
    vec![doc! {"$set": {"updated_at": &now, "expires_at": date_add(&now, ttl_ms)}}]
}

fn date_add_now(amount_ms: i64) -> Document {
    date_add(&Bson::String("$$NOW".into()), amount_ms)
}

fn date_add(start: &Bson, amount_ms: i64) -> Document {
    doc! {
        "$dateAdd": {
            "startDate": start,
            "unit": "millisecond",
            "amount": amount_ms,
        }
    }
}

fn claimable_stage() -> Document {
    doc! {
        "$set": {
            "__claimable": {
                "$lte": [
                    { "$ifNull": ["$expires_at", DateTime::from_millis(0)] },
                    "$$NOW",
                ]
            },
        }
    }
}

fn exact_lease_filter(id: &str, holder: &CoordinationHolder, lease_id: &str) -> Document {
    doc! {
        "_id": id,
        "holder.instance_id": &holder.instance_id,
        "holder.generation_id": &holder.generation_id,
        "lease_id": lease_id,
    }
}

pub(crate) fn active_lease_filter(
    id: &str,
    holder: &CoordinationHolder,
    lease_id: &str,
) -> Document {
    let mut filter = exact_lease_filter(id, holder, lease_id);
    filter.insert("$expr", doc! { "$gt": ["$expires_at", "$$NOW"] });
    filter
}

// A task-local clock lets database integration tests cross an exact window
// boundary without depending on the runner's speed. Production uses $$NOW.
#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_RATE_WINDOW_NOW: std::cell::Cell<DateTime>;
}

fn rate_window_now() -> Bson {
    #[cfg(test)]
    if let Ok(now) = TEST_RATE_WINDOW_NOW.try_with(|clock| clock.get()) {
        return Bson::DateTime(now);
    }
    Bson::String("$$NOW".into())
}

fn rate_window_start(window_ms: i64) -> Document {
    doc! {
        "$dateTrunc": {
            "date": rate_window_now(),
            "unit": "millisecond",
            "binSize": window_ms,
        }
    }
}

fn rate_window_pipeline(
    namespace: &str,
    key_hash: &str,
    admission_id: &str,
    limit: i64,
    window_ms: i64,
) -> Vec<Document> {
    let current_window = rate_window_start(window_ms);
    vec![
        doc! {
            "$set": {
                "__current_window": current_window.clone(),
                "__new_window": {
                    "$ne": [
                        { "$ifNull": ["$window_start", DateTime::from_millis(0)] },
                        current_window,
                    ]
                },
            }
        },
        doc! {
            "$set": {
                "namespace": namespace,
                "key_hash": key_hash,
                "window_start": "$__current_window",
                "count": {
                    "$cond": [
                        "$__new_window",
                        if limit > 0 { 1_i64 } else { 0_i64 },
                        {
                            "$cond": [
                                { "$lt": [{ "$ifNull": ["$count", 0_i64] }, limit] },
                                { "$add": [{ "$ifNull": ["$count", 0_i64] }, 1_i64] },
                                { "$ifNull": ["$count", 0_i64] },
                            ]
                        },
                    ]
                },
                "last_admission_id": {
                    "$cond": [
                        { "$or": [
                            { "$and": ["$__new_window", limit > 0] },
                            { "$and": [
                                { "$not": ["$__new_window"] },
                                { "$lt": [{ "$ifNull": ["$count", 0_i64] }, limit] },
                            ] },
                        ] },
                        admission_id,
                        { "$ifNull": ["$last_admission_id", Bson::Null] },
                    ]
                },
                "updated_at": rate_window_now(),
                "expires_at": {
                    "$dateAdd": {
                        "startDate": "$__current_window",
                        "unit": "millisecond",
                        "amount": window_ms.saturating_mul(2),
                    }
                },
            }
        },
        doc! { "$unset": ["__current_window", "__new_window"] },
    ]
}

fn token_bucket_pipeline(
    namespace: &str,
    key_hash: &str,
    admission_id: &str,
    refill_units_per_ms: i64,
    capacity: i64,
    retention_ms: i64,
) -> Vec<Document> {
    vec![
        doc! {
            "$set": {
                "__elapsed_ms": {
                    "$max": [
                        0_i64,
                        {
                            "$dateDiff": {
                                "startDate": { "$ifNull": ["$last_refill_at", "$$NOW"] },
                                "endDate": "$$NOW",
                                "unit": "millisecond",
                            }
                        },
                    ]
                },
            }
        },
        doc! {
            "$set": {
                "__available": {
                    "$min": [
                        capacity,
                        {
                            "$add": [
                                { "$ifNull": ["$tokens_millis", capacity] },
                                { "$multiply": ["$__elapsed_ms", refill_units_per_ms] },
                            ]
                        },
                    ]
                },
            }
        },
        doc! {
            "$set": {
                "namespace": namespace,
                "key_hash": key_hash,
                "tokens_millis": {
                    "$cond": [
                        { "$gte": ["$__available", TOKEN_SCALE] },
                        { "$subtract": ["$__available", TOKEN_SCALE] },
                        "$__available",
                    ]
                },
                "last_refill_at": "$$NOW",
                "last_admission_id": {
                    "$cond": [
                        { "$gte": ["$__available", TOKEN_SCALE] },
                        admission_id,
                        { "$ifNull": ["$last_admission_id", Bson::Null] },
                    ]
                },
                "updated_at": "$$NOW",
                "expires_at": date_add_now(retention_ms),
            }
        },
        doc! { "$unset": ["__elapsed_ms", "__available"] },
    ]
}

fn slot_start(lease_id: &str, limit: u32) -> u32 {
    let digest = Sha256::digest(lease_id.as_bytes());
    let seed = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    seed % limit
}

fn event_state(state: EventDedupState) -> &'static str {
    match state {
        EventDedupState::Claimed => "claimed",
        EventDedupState::Committed => "committed",
    }
}

fn is_duplicate_key_error(error: &mongodb::error::Error) -> bool {
    match error.kind.as_ref() {
        mongodb::error::ErrorKind::Command(command) => command.code == 11000,
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write)) => {
            write.code == 11000
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::{Mutex, Notify};
    use tokio::time::{advance, timeout};

    fn lease() -> (ClusterLeaseRuntime, LeaseToken) {
        let holder = CoordinationHolder {
            instance_id: "instance".into(),
            generation_id: "generation".into(),
        };
        let runtime = ClusterLeaseRuntime::new(
            holder.clone(),
            Duration::from_secs(8),
            Duration::from_secs(2),
        );
        let token = LeaseToken {
            name: "work".into(),
            holder,
            lease_id: "lease".into(),
            dispatched_at: Instant::now(),
        };
        (runtime, token)
    }

    #[tokio::test(start_paused = true)]
    async fn leased_work_progresses_while_renewal_waits_for_the_same_mutex() {
        let (runtime, token) = lease();
        let mutex = Mutex::new(Vec::new());
        let guard = mutex.lock().await;
        let work_queued = Notify::new();
        let renewal_queued = Notify::new();
        let renewed = Notify::new();
        let work = async {
            work_queued.notify_one();
            mutex.lock().await.push("work");
            renewed.notified().await;
        };
        let run = runtime.run_with_renewal(&token, work, || async {
            renewal_queued.notify_one();
            mutex.lock().await.push("renewal");
            renewed.notify_one();
            Ok(true)
        });
        // Both notifications precede a pending lock in the same poll.
        let third = async {
            work_queued.notified().await;
            advance(runtime.renew_interval).await;
            renewal_queued.notified().await;
            let waiter = mutex.lock();
            tokio::pin!(waiter);
            assert!(futures::poll!(&mut waiter).is_pending());
            drop(guard);
            waiter.await.push("third");
        };
        let (result, ()) = timeout(runtime.ttl, async { tokio::join!(run, third) })
            .await
            .expect("all three mutex waiters complete");
        assert_eq!(result, Some(()));
        assert_eq!(mutex.into_inner(), ["work", "renewal", "third"]);
    }

    #[tokio::test(start_paused = true)]
    async fn refusal_and_error_end_ownership_on_the_first_renewal() {
        for reply in [Ok(false), Err(AppError::Internal("renewal error".into()))] {
            let (runtime, token) = lease();
            let mut reply = Some(reply);
            let outcome = runtime
                .run_with_renewal(&token, std::future::pending::<()>(), || {
                    std::future::ready(reply.take().unwrap())
                })
                .await;
            assert_eq!(outcome, None);
            assert_eq!(token.dispatched_at.elapsed(), runtime.renew_interval);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expired_acquisition_never_enters_work() {
        let (runtime, token) = lease();
        advance(runtime.ttl + Duration::from_secs(1) + Duration::from_micros(500)).await;
        let mut entries = 0;
        let result = runtime
            .run_with_renewal(&token, async { entries += 1 }, || {
                std::future::ready(Ok(true))
            })
            .await;
        assert_eq!(result, None);
        assert_eq!(entries, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_acquisition_renews_on_the_dispatch_schedule() {
        let (runtime, token) = lease();
        advance(runtime.ttl - Duration::from_secs(1)).await;
        let mut renewals = 0;
        let result = runtime
            .run_with_renewal(&token, std::future::pending::<()>(), || {
                renewals += 1;
                std::future::ready(Ok(false))
            })
            .await;
        assert_eq!(result, None);
        assert_eq!(renewals, 1);
        assert!(token.dispatched_at.elapsed() < runtime.ttl);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_renewal_is_bounded_by_the_last_confirmed_request_start() {
        let (runtime, token) = lease();
        let mut delays = [Duration::from_secs(1), runtime.ttl].into_iter();
        let outcome = runtime
            .run_with_renewal(&token, std::future::pending::<()>(), || {
                let delay = delays.next().unwrap();
                async move {
                    tokio::time::sleep(delay).await;
                    Ok(true)
                }
            })
            .await;
        assert_eq!(outcome, None);
        let elapsed = token.dispatched_at.elapsed();
        assert!(elapsed > runtime.ttl && elapsed < runtime.renew_interval + runtime.ttl);
    }

    #[tokio::test(start_paused = true)]
    async fn late_success_does_not_restore_ownership() {
        let (runtime, token) = lease();
        let reply = Notify::new();
        let run = runtime.run_with_renewal(&token, std::future::pending::<()>(), || async {
            reply.notified().await;
            Ok(true)
        });
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        advance(runtime.renew_interval).await;
        assert!(futures::poll!(&mut run).is_pending());
        advance(runtime.ttl).await;
        reply.notify_one();
        assert_eq!(futures::poll!(&mut run), std::task::Poll::Ready(None));
    }

    #[tokio::test(start_paused = true)]
    async fn loss_wins_when_completion_is_ready_on_the_same_tick() {
        let (runtime, token) = lease();
        let result = runtime
            .run_with_renewal(&token, tokio::time::sleep(runtime.renew_interval), || {
                std::future::ready(Ok(false))
            })
            .await;
        assert_eq!(result, None);
    }

    #[tokio::test(start_paused = true)]
    async fn work_can_finish_during_a_pending_renewal() {
        let (runtime, token) = lease();
        let started = Notify::new();
        let result = runtime
            .run_with_renewal(&token, started.notified(), || async {
                started.notify_one();
                std::future::pending().await
            })
            .await;
        assert_eq!(result, Some(()));
    }
}

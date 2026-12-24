use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{Document, doc};
use mongodb::options::{FindOneAndUpdateOptions, FindOptions, ReturnDocument};

use crate::errors::{AppError, AppResult};
use crate::models::oracle_pool::OraclePool;
use crate::models::oracle_session::COLLECTION_NAME as ORACLE_SESSIONS;
use crate::models::oracle_task::COLLECTION_NAME as ORACLE_TASKS;
use crate::models::oracle_worker::{
    COLLECTION_NAME as ORACLE_WORKERS, OracleWorker, OracleWorkerDesiredState, worker_doc_id,
};
use crate::models::oracle_worker_command::{
    COLLECTION_NAME as ORACLE_WORKER_COMMANDS, OracleWorkerCommand, OracleWorkerCommandKind,
    OracleWorkerCommandStatus,
};
use crate::services::{oracle_pool_service, oracle_worker_enrollment_service as enrollment};

mod management;
pub use management::{
    cancel_worker_command, enqueue_worker_command, forget_authorized_worker, list_worker_commands,
};

const LABEL_ALLOCATION_ATTEMPTS: usize = 16;
const MAX_CAPABILITIES: usize = 32;
const MAX_METADATA_LEN: usize = 128;
const COMMAND_DEADLINE_HOURS: i64 = 24;
const COMMAND_DELIVERY_LEASE_SECS: i64 = 60;
pub(crate) const COMMAND_RETENTION_DAYS: i64 = 7;
const MAX_COMMAND_DELIVERIES: u32 = 10;
const COMMAND_EXPIRY_BATCH_SIZE: i64 = 256;
/// Presence newer than this counts as online for `forget` safety checks.
const FORGET_ONLINE_WINDOW_SECS: i64 = 90;

#[derive(Default, Clone)]
pub struct WorkerPresenceInput {
    pub worker_label: String,
    pub current_task_id: Option<String>,
    pub script_version: Option<String>,
    pub instance_id: Option<String>,
    pub platform: Option<String>,
    pub capabilities: Vec<String>,
    pub logged_in: Option<bool>,
    pub chrome_alive: Option<bool>,
    pub last_error: Option<String>,
    pub cooldown_remaining_secs: Option<u32>,
}

#[derive(Clone)]
pub struct CommandReport {
    pub command_id: String,
    pub succeeded: bool,
    pub result_code: Option<String>,
}

fn valid_metadata(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_METADATA_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub(crate) fn valid_script_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_METADATA_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

fn normalize_capabilities(values: Vec<String>) -> AppResult<Vec<String>> {
    if values.len() > MAX_CAPABILITIES {
        return Err(AppError::ValidationError(format!(
            "worker capabilities exceed {MAX_CAPABILITIES} entries"
        )));
    }
    let mut unique = HashSet::new();
    let mut normalized = Vec::new();
    for value in values {
        let value = value.trim();
        if !valid_metadata(value) {
            return Err(AppError::ValidationError(
                "worker capability contains unsupported characters".to_string(),
            ));
        }
        if unique.insert(value.to_string()) {
            normalized.push(value.to_string());
        }
    }
    normalized.sort();
    Ok(normalized)
}

fn optional_metadata(value: Option<String>, field: &str) -> AppResult<Option<String>> {
    value
        .map(|value| {
            if valid_metadata(&value) {
                Ok(value)
            } else {
                Err(AppError::ValidationError(format!(
                    "{field} contains unsupported characters"
                )))
            }
        })
        .transpose()
}

#[derive(Debug)]
pub struct AllocatedWorker {
    pub worker: OracleWorker,
    /// True when an existing unbound (legacy) presence row was taken over
    /// instead of creating a fresh label.
    pub adopted: bool,
}

pub(super) fn provisioned_worker(
    pool: &OraclePool,
    label: &str,
    now: chrono::DateTime<Utc>,
) -> OracleWorker {
    OracleWorker {
        cooldown_until: None,
        id: worker_doc_id(&pool.id, label),
        pool_id: pool.id.clone(),
        worker_label: label.to_string(),
        generation: Some(uuid::Uuid::new_v4().to_string()),
        last_seen_at: now - Duration::days(365),
        current_task_id: None,
        script_version: None,
        page_url: None,
        first_seen_at: None,
        provisioned_at: Some(now),
        instance_id: None,
        enrollment: None,
        platform: None,
        capabilities: Vec::new(),
        desired_state: OracleWorkerDesiredState::Active,
        logged_in: None,
        chrome_alive: None,
        last_error: None,
    }
}

/// Reserve a worker label for a managed installation.
///
/// With `requested_label`, the label is validated and either created, adopted
/// (an existing row with no installation binding, i.e. a legacy worker, is
/// taken over; the legacy process is rejected on its next poll once the new
/// installation binds), or refused with `OracleWorkerLabelUnavailable` when it
/// is bound to another installation. Without a request a unique random label
/// is generated.
#[cfg(test)]
pub async fn allocate_worker(
    db: &mongodb::Database,
    pool: &OraclePool,
    requested_label: Option<&str>,
) -> AppResult<AllocatedWorker> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_requested_label = requested_label.map(str::to_owned);
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_requested_label,
            ),
            |mongo_session, (transaction_db, transaction_pool, transaction_requested_label)| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let requested_label = transaction_requested_label.as_deref();
                    crate::services::api_key_mutation_service::transaction_result(
                        allocate_worker_in_session(db, mongo_session, pool, requested_label).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn allocate_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    requested_label: Option<&str>,
) -> AppResult<AllocatedWorker> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    let workers = db.collection::<OracleWorker>(ORACLE_WORKERS);
    if let Some(label) = requested_label {
        super::oracle_task_service::validate_worker_label(label)?;
        let now = Utc::now();
        let adopted = workers
            .find_one_and_update(
                doc! {
                    "_id": worker_doc_id(&pool.id, label),
                    "pool_id": &pool.id,
                    "$or": [
                        { "instance_id": null },
                        { "instance_id": { "$exists": false } },
                    ],
                },
                doc! { "$set": { "provisioned_at": bson::DateTime::from_chrono(now) } },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .return_document(ReturnDocument::After)
                    .build(),
            )
            .session(&mut *mongo_session)
            .await?;
        if let Some(worker) = adopted {
            return Ok(AllocatedWorker {
                worker,
                adopted: true,
            });
        }
        let worker = provisioned_worker(pool, label, now);
        if workers
            .find_one(doc! {"_id": &worker.id})
            .session(&mut *mongo_session)
            .await?
            .is_some()
        {
            return Err(AppError::OracleWorkerLabelUnavailable(format!(
                "worker label '{label}' is bound to another installation"
            )));
        }
        workers
            .insert_one(&worker)
            .session(&mut *mongo_session)
            .await?;
        return Ok(AllocatedWorker {
            worker,
            adopted: false,
        });
    }
    for _ in 0..LABEL_ALLOCATION_ATTEMPTS {
        let label = format!("worker-{}", hex::encode(crate::crypto::random_bytes::<5>()));
        let worker = provisioned_worker(pool, &label, Utc::now());
        if workers
            .find_one(doc! {"_id": &worker.id})
            .session(&mut *mongo_session)
            .await?
            .is_some()
        {
            continue;
        }
        workers
            .insert_one(&worker)
            .session(&mut *mongo_session)
            .await?;
        return Ok(AllocatedWorker {
            worker,
            adopted: false,
        });
    }

    Err(AppError::OracleWorkerLabelUnavailable(
        "could not allocate a unique worker label".to_string(),
    ))
}

#[cfg(test)]
pub async fn report_presence(
    db: &mongodb::Database,
    pool: &OraclePool,
    input: WorkerPresenceInput,
) -> AppResult<OracleWorker> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool, input),
            |mongo_session, (transaction_db, transaction_pool, input)| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    crate::services::api_key_mutation_service::transaction_result(
                        report_presence_in_session(db, mongo_session, pool, input.clone()).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn report_presence_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    input: WorkerPresenceInput,
) -> AppResult<OracleWorker> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    report_presence_for_worker_in_session(db, mongo_session, pool, input, None).await
}

pub async fn report_presence_for_worker(
    db: &mongodb::Database,
    pool: &OraclePool,
    input: WorkerPresenceInput,
    authorized_worker: Option<&OracleWorker>,
) -> AppResult<OracleWorker> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_authorized_worker = authorized_worker.cloned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                input,
                transaction_authorized_worker,
            ),
            |mongo_session,
             (transaction_db, transaction_pool, input, transaction_authorized_worker)| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let authorized_worker = transaction_authorized_worker.as_ref();
                    crate::services::api_key_mutation_service::transaction_result(
                        report_presence_for_worker_in_session(
                            db,
                            mongo_session,
                            pool,
                            input.clone(),
                            authorized_worker,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn report_presence_for_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    input: WorkerPresenceInput,
    authorized_worker: Option<&OracleWorker>,
) -> AppResult<OracleWorker> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    let mut capabilities = normalize_capabilities(input.capabilities)?;
    let script_version = input
        .script_version
        .map(|value| {
            if valid_script_version(&value) {
                Ok(value)
            } else {
                Err(AppError::ValidationError(
                    "script_version contains unsupported characters".to_string(),
                ))
            }
        })
        .transpose()?;
    let instance_id = optional_metadata(input.instance_id, "instance_id")?;
    let platform = optional_metadata(input.platform, "platform")?;
    let last_error = input
        .last_error
        .map(|value| {
            if super::oracle_task_service::valid_failure_detail(&value) || valid_metadata(&value) {
                Ok(value)
            } else {
                Err(AppError::ValidationError("invalid last_error".to_string()))
            }
        })
        .transpose()?;
    let current_task_id = optional_metadata(input.current_task_id, "current_task_id")?;
    let existing = if let Some(worker) = authorized_worker {
        if worker.worker_label != input.worker_label
            || worker.pool_id != pool.id
            || worker.instance_id != instance_id
        {
            return Err(AppError::OracleWorkerTokenInvalid);
        }
        enrollment::ensure_current_worker_in_session(db, mongo_session, worker).await?;
        Some(worker.clone())
    } else {
        ensure_instance_matches_in_session(
            db,
            mongo_session,
            pool,
            &input.worker_label,
            instance_id.as_deref(),
        )
        .await?;
        db.collection::<OracleWorker>(ORACLE_WORKERS)
            .find_one(doc! { "_id": worker_doc_id(&pool.id, &input.worker_label) })
            .session(&mut *mongo_session)
            .await?
    };
    if existing.is_some_and(|worker| worker.enrollment.is_some()) {
        capabilities.retain(|capability| {
            capability != "saved_login_v1" && capability != "session_import_v1"
        });
    }

    let now = Utc::now();
    let mut set = doc! {
        "pool_id": &pool.id,
        "worker_label": &input.worker_label,
        "last_seen_at": bson::DateTime::from_chrono(now),
        "capabilities": &capabilities,
    };
    if let Some(seconds) = input.cooldown_remaining_secs {
        if seconds > 86_400 {
            return Err(AppError::ValidationError(
                "cooldown exceeds one day".to_string(),
            ));
        }
        set.insert(
            "cooldown_until",
            if seconds == 0 {
                bson::Bson::Null
            } else {
                bson::Bson::DateTime(bson::DateTime::from_chrono(
                    now + Duration::seconds(i64::from(seconds)),
                ))
            },
        );
    }
    for (key, value) in [
        ("script_version", script_version),
        ("platform", platform),
        ("last_error", last_error),
    ] {
        match value {
            Some(value) => {
                set.insert(key, value);
            }
            None => {
                set.insert(key, bson::Bson::Null);
            }
        }
    }
    if let Some(instance_id) = instance_id.as_deref() {
        set.insert("instance_id", instance_id);
    }
    match current_task_id {
        Some(task_id) => set.insert("current_task_id", task_id),
        None => set.insert("current_task_id", bson::Bson::Null),
    };
    match input.logged_in {
        Some(value) => set.insert("logged_in", value),
        None => set.insert("logged_in", bson::Bson::Null),
    };
    match input.chrome_alive {
        Some(value) => set.insert("chrome_alive", value),
        None => set.insert("chrome_alive", bson::Bson::Null),
    };

    let mut filter = authorized_worker
        .map(enrollment::worker_filter)
        .unwrap_or_else(|| doc! { "_id": worker_doc_id(&pool.id, &input.worker_label) });
    if let Some(instance_id) = instance_id.as_deref() {
        filter.insert("instance_id", instance_id);
    }
    db.collection::<OracleWorker>(ORACLE_WORKERS)
        .find_one_and_update(
            filter,
            doc! {
                "$set": set,
                "$unset": { "page_url": "" },
                "$setOnInsert": {
                    "first_seen_at": bson::DateTime::from_chrono(now),
                    "generation": uuid::Uuid::new_v4().to_string(),
                    "desired_state": "active",
                },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .upsert(authorized_worker.is_none())
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?
        .ok_or(AppError::OracleWorkerTokenInvalid)
}

pub async fn ensure_instance_matches(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    instance_id: Option<&str>,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_instance_id = instance_id.map(str::to_owned);
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_instance_id,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_instance_id,
            )| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let instance_id = transaction_instance_id.as_deref();
                    crate::services::api_key_mutation_service::transaction_result(
                        ensure_instance_matches_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            instance_id,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn ensure_instance_matches_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    instance_id: Option<&str>,
) -> AppResult<()> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    super::oracle_task_service::validate_worker_label(worker_label)?;
    let instance_id = instance_id
        .map(|value| optional_metadata(Some(value.to_string()), "instance_id"))
        .transpose()?
        .flatten();
    let workers = db.collection::<OracleWorker>(ORACLE_WORKERS);

    let Some(instance_id) = instance_id else {
        let existing = workers
            .find_one(doc! { "_id": worker_doc_id(&pool.id, worker_label) })
            .session(&mut *mongo_session)
            .await?;
        if existing.is_some_and(|worker| worker.instance_id.is_some()) {
            return Err(AppError::OracleWorkerLabelUnavailable(format!(
                "worker label '{worker_label}' is bound to another installation"
            )));
        }
        return Ok(());
    };

    let now = Utc::now();
    let result = workers
        .find_one_and_update(
            doc! {
                "_id": worker_doc_id(&pool.id, worker_label),
                "$or": [
                    { "instance_id": &instance_id },
                    { "instance_id": null },
                    { "instance_id": { "$exists": false } },
                ],
            },
            doc! {
                "$set": { "instance_id": &instance_id },
                "$setOnInsert": {
                    "pool_id": &pool.id,
                    "worker_label": worker_label,
                    "last_seen_at": bson::DateTime::from_chrono(now),
                    "first_seen_at": bson::DateTime::from_chrono(now),
                    "generation": uuid::Uuid::new_v4().to_string(),
                    "desired_state": "active",
                },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .upsert(true)
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await;

    match result {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(AppError::Internal(
            "worker instance binding returned no row".to_string(),
        )),
        Err(error) if oracle_pool_service::is_duplicate_key(&error) => {
            Err(AppError::OracleWorkerLabelUnavailable(format!(
                "worker label '{worker_label}' is bound to another installation"
            )))
        }
        Err(error) => Err(error.into()),
    }
}

/// Count workers per pool whose heartbeat is newer than `window_secs`,
/// matching the recency window `pool_status` uses for `active_workers`.
/// One aggregation for all pools; pools with no online worker are absent.
pub async fn count_online_workers_by_pool(
    db: &mongodb::Database,
    pool_ids: &[String],
    window_secs: i64,
) -> AppResult<HashMap<String, u32>> {
    if pool_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let cutoff = Utc::now() - Duration::seconds(window_secs);
    let pipeline = vec![
        doc! { "$match": {
            "pool_id": { "$in": pool_ids },
            "last_seen_at": { "$gte": bson::DateTime::from_chrono(cutoff) },
        }},
        doc! { "$group": { "_id": "$pool_id", "count": { "$sum": 1 } } },
    ];
    let mut cursor = db
        .collection::<Document>(ORACLE_WORKERS)
        .aggregate(pipeline)
        .await?;
    let mut counts = HashMap::new();
    while let Some(row) = cursor.try_next().await? {
        let pool_id = row.get_str("_id").unwrap_or_default().to_string();
        let count = row.get_i32("count").map(|n| n.max(0) as u32).unwrap_or(0);
        counts.insert(pool_id, count);
    }
    Ok(counts)
}

pub async fn count_online_workers(
    db: &mongodb::Database,
    pool_id: &str,
    window_secs: i64,
) -> AppResult<u32> {
    let counts = count_online_workers_by_pool(db, &[pool_id.to_string()], window_secs).await?;
    Ok(counts.get(pool_id).copied().unwrap_or(0))
}

pub async fn list_workers(db: &mongodb::Database, pool_id: &str) -> AppResult<Vec<OracleWorker>> {
    Ok(db
        .collection::<OracleWorker>(ORACLE_WORKERS)
        .find(doc! { "pool_id": pool_id })
        .with_options(
            FindOptions::builder()
                .sort(doc! { "worker_label": 1 })
                .build(),
        )
        .await?
        .try_collect()
        .await?)
}

pub async fn get_worker(
    db: &mongodb::Database,
    pool_id: &str,
    label: &str,
) -> AppResult<OracleWorker> {
    db.collection::<OracleWorker>(ORACLE_WORKERS)
        .find_one(doc! { "_id": worker_doc_id(pool_id, label), "pool_id": pool_id })
        .await?
        .ok_or_else(|| AppError::OracleWorkerNotFound(label.to_string()))
}

pub(crate) async fn get_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    label: &str,
) -> AppResult<OracleWorker> {
    db.collection::<OracleWorker>(ORACLE_WORKERS)
        .find_one(doc! { "_id": worker_doc_id(pool_id, label), "pool_id": pool_id })
        .session(&mut *mongo_session)
        .await?
        .ok_or_else(|| AppError::OracleWorkerNotFound(label.to_string()))
}

#[cfg(test)]
pub async fn accepts_new_tasks(
    db: &mongodb::Database,
    pool_id: &str,
    label: &str,
) -> AppResult<bool> {
    let worker = db
        .collection::<OracleWorker>(ORACLE_WORKERS)
        .find_one(doc! { "_id": worker_doc_id(pool_id, label) })
        .await?;
    Ok(worker.is_none_or(|worker| {
        worker.desired_state == OracleWorkerDesiredState::Active
            && worker
                .cooldown_until
                .is_none_or(|until| until <= Utc::now())
    }))
}

pub(crate) async fn accepts_new_tasks_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    label: &str,
) -> AppResult<bool> {
    let worker = db
        .collection::<OracleWorker>(ORACLE_WORKERS)
        .find_one(doc! { "_id": worker_doc_id(pool_id, label) })
        .session(&mut *mongo_session)
        .await?;
    Ok(worker.is_none_or(|worker| {
        worker.desired_state == OracleWorkerDesiredState::Active
            && worker
                .cooldown_until
                .is_none_or(|until| until <= Utc::now())
    }))
}

fn required_capability(kind: &OracleWorkerCommandKind) -> &'static str {
    match kind {
        OracleWorkerCommandKind::Upgrade => "upgrade_v1",
        OracleWorkerCommandKind::SessionImport => "session_import_v1",
        _ => "commands_v1",
    }
}

#[cfg(test)]
pub async fn enqueue_command(
    db: &mongodb::Database,
    pool_id: &str,
    actor_user_id: &str,
    worker_label: &str,
    kind: OracleWorkerCommandKind,
    snapshot_id: Option<String>,
    bundle: Option<(String, String)>,
) -> AppResult<OracleWorkerCommand> {
    let pool = oracle_pool_service::get_pool(db, pool_id).await?;
    let worker = get_worker(db, pool_id, worker_label).await?;
    enqueue_worker_command(db, &pool, &worker, actor_user_id, kind, snapshot_id, bundle).await
}

#[cfg(test)]
pub(super) async fn expire_stale_commands_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: Option<&str>,
) -> AppResult<()> {
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, pool_id).await?;

    expire_stale_commands_filtered_in_session(db, mongo_session, pool_id, worker_label, None).await
}

pub(super) async fn expire_stale_commands_filtered_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: Option<&str>,
    worker_generation: Option<&Option<String>>,
) -> AppResult<()> {
    let now = Utc::now();
    let now_bson = bson::DateTime::from_chrono(now);
    let mut filter = doc! {
        "pool_id": pool_id,
        "status": { "$in": ["queued", "delivered"] },
        "$or": [
            {"deadline_at": {"$lt": now_bson}},
            {"delivery_count": {"$gte": i64::from(MAX_COMMAND_DELIVERIES)}},
        ],
    };
    if let Some(label) = worker_label {
        filter.insert("worker_label", label);
    }
    if let Some(generation) = worker_generation {
        filter.insert("worker_generation", generation);
    }
    // Commands have no inventory cap. Each heartbeat/list settles at most one
    // ID-only batch; delivery independently excludes dead/exhausted commands.
    let commands = db.collection::<Document>(ORACLE_WORKER_COMMANDS);
    let rows: Vec<Document> = commands
        .find(filter)
        .projection(doc! {"_id":1,"deadline_at":1,"worker_label":1})
        .sort(doc! {"_id":1})
        .limit(COMMAND_EXPIRY_BATCH_SIZE)
        .session(&mut *mongo_session)
        .await?
        .stream(&mut *mongo_session)
        .try_collect()
        .await?;
    let mut deadline_ids = Vec::new();
    let mut exhausted_ids = Vec::new();
    let mut affected_labels = HashSet::new();
    if let Some(label) = worker_label {
        affected_labels.insert(label.to_owned());
    }
    for row in rows {
        if let Ok(label) = row.get_str("worker_label") {
            affected_labels.insert(label.to_owned());
        }
        let id = row
            .get("_id")
            .cloned()
            .ok_or_else(|| AppError::Internal("invalid Oracle command ID".into()))?;
        if row
            .get_datetime("deadline_at")
            .is_ok_and(|deadline| *deadline < now_bson)
        {
            deadline_ids.push(id);
        } else {
            exhausted_ids.push(id);
        }
    }
    for (ids, exhausted) in [(deadline_ids, false), (exhausted_ids, true)] {
        if ids.is_empty() {
            continue;
        }
        let mut set = doc! {
            "status":"expired", "completed_at":now_bson, "updated_at":now_bson,
            "expires_at":bson::DateTime::from_chrono(now + Duration::days(COMMAND_RETENTION_DAYS)),
        };
        if exhausted {
            set.insert("result_code", "delivery_exhausted");
        }
        commands
            .update_many(doc! {"_id":{"$in":ids}}, doc! {"$set":set})
            .session(&mut *mongo_session)
            .await?;
    }
    // Pool-wide test callers reconcile only this bounded batch's affected
    // workers. Remaining expired commands are the durable cursor. Production
    // label-specific callers also repair their current worker on every poll.
    for label in affected_labels {
        let mut latest_filter = doc! { "pool_id": pool_id, "worker_label": label };
        if let Some(generation) = worker_generation {
            latest_filter.insert("worker_generation", generation);
        }
        if let Some(latest) = db
            .collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
            .find_one(latest_filter)
            .sort(doc! { "created_at": -1 })
            .session(&mut *mongo_session)
            .await?
        {
            reconcile_desired_state_in_session(db, mongo_session, &latest).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub async fn deliver_next_command(
    db: &mongodb::Database,
    pool_id: &str,
    worker_label: &str,
    capabilities: &[String],
) -> AppResult<Option<OracleWorkerCommand>> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let transaction_worker_label = worker_label.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool_id,
                transaction_worker_label,
                capabilities,
            ),
            |mongo_session, context| {
                let (transaction_db, transaction_pool_id, transaction_worker_label, capabilities) =
                    context;
                Box::pin(async move {
                    let capabilities = *capabilities;
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    let worker_label = transaction_worker_label.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        deliver_next_command_in_session(
                            db,
                            mongo_session,
                            pool_id,
                            worker_label,
                            capabilities,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn deliver_next_command_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: &str,
    capabilities: &[String],
) -> AppResult<Option<OracleWorkerCommand>> {
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, pool_id).await?;

    let worker = get_worker_in_session(db, mongo_session, pool_id, worker_label).await?;
    let pool =
        crate::services::oracle_mutation_service::lookup_pool(db, mongo_session, pool_id, false)
            .await?;
    deliver_next_command_for_worker_in_session(db, mongo_session, &pool, &worker, capabilities)
        .await
}

pub async fn deliver_next_command_for_worker(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker: &OracleWorker,
    capabilities: &[String],
) -> AppResult<Option<OracleWorkerCommand>> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker = worker.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker,
                capabilities,
            ),
            |mongo_session,
             (transaction_db, transaction_pool, transaction_worker, capabilities)| {
                Box::pin(async move {
                    let capabilities = *capabilities;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker = &*transaction_worker;
                    crate::services::api_key_mutation_service::transaction_result(
                        deliver_next_command_for_worker_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker,
                            capabilities,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn deliver_next_command_for_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker: &OracleWorker,
    capabilities: &[String],
) -> AppResult<Option<OracleWorkerCommand>> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    enrollment::ensure_current_worker_in_session(db, mongo_session, worker).await?;
    let pool_id = &worker.pool_id;
    let worker_label = &worker.worker_label;
    expire_stale_commands_filtered_in_session(
        db,
        mongo_session,
        pool_id,
        Some(worker_label),
        Some(&worker.generation),
    )
    .await?;
    if !capabilities.iter().any(|value| value == "commands_v1") {
        return Ok(None);
    }

    let now = Utc::now();
    let commands = db.collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS);
    // The production unique index spans generations. Retire orphan deliveries
    // before considering current-generation commands; never deliver them to a
    // replacement installation.
    commands.update_many(doc! {"pool_id":pool_id,"worker_label":worker_label,
        "worker_generation":{"$ne":&worker.generation},"status":"delivered"},
        doc! {"$set":{"status":"expired","result_code":"worker_replaced",
        "completed_at":bson::DateTime::from_chrono(now),"updated_at":bson::DateTime::from_chrono(now),
        "expires_at":bson::DateTime::from_chrono(now + Duration::days(COMMAND_RETENTION_DAYS))}})
        .session(&mut *mongo_session).await?;
    let delivered = commands
        .find_one(doc! {"pool_id":pool_id,"worker_label":worker_label,"status":"delivered"})
        .session(&mut *mongo_session)
        .await?;
    if let Some(command) = &delivered
        && command
            .delivery_lease_expires_at
            .is_some_and(|until| until > now)
    {
        return Ok(None);
    }
    let lease = now + Duration::seconds(COMMAND_DELIVERY_LEASE_SECS);
    let result = db
        .collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
        .find_one_and_update(
            { let mut filter = doc! {
                "pool_id": pool_id,
                "worker_label": worker_label,
                "worker_generation": &worker.generation,
                "deadline_at": { "$gt": bson::DateTime::from_chrono(now) },
                "delivery_count": { "$lt": i64::from(MAX_COMMAND_DELIVERIES) },
                "required_capability": { "$in": capabilities },
                "$or": [
                    { "status": "queued" },
                    {
                        "status": "delivered",
                        "delivery_lease_expires_at": { "$lte": bson::DateTime::from_chrono(now) },
                    },
                ],
            }; if let Some(command) = &delivered { filter.insert("_id", &command.id); } filter },
            doc! {
                "$set": {
                    "status": "delivered",
                    "delivered_at": bson::DateTime::from_chrono(now),
                    "delivery_lease_expires_at": bson::DateTime::from_chrono(lease),
                    "updated_at": bson::DateTime::from_chrono(now),
                },
                "$inc": { "delivery_count": 1_i64 },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .sort(doc! { "created_at": 1 })
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await;
    match result {
        Ok(command) => Ok(command),

        Err(error) => Err(error.into()),
    }
}

pub(super) async fn reconcile_desired_state_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    command: &OracleWorkerCommand,
) -> AppResult<()> {
    let pending = db
        .collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
        .find_one(doc! {
            "pool_id": &command.pool_id,
            "worker_label": &command.worker_label,
            "worker_generation": &command.worker_generation,
            "status": { "$in": ["queued", "delivered"] },
        })
        .sort(doc! { "created_at": 1 })
        .session(&mut *mongo_session)
        .await?;
    let desired = if pending.is_some() {
        OracleWorkerDesiredState::Draining
    } else {
        match (&command.kind, &command.status) {
            (OracleWorkerCommandKind::Drain, OracleWorkerCommandStatus::Succeeded) => {
                OracleWorkerDesiredState::Draining
            }
            (
                OracleWorkerCommandKind::Resume,
                OracleWorkerCommandStatus::Failed | OracleWorkerCommandStatus::Expired,
            ) => OracleWorkerDesiredState::Draining,
            _ => OracleWorkerDesiredState::Active,
        }
    };
    let desired = match desired {
        OracleWorkerDesiredState::Active => "active",
        OracleWorkerDesiredState::Draining => "draining",
    };
    db.collection::<Document>(ORACLE_WORKERS)
        .update_one(
            doc! { "_id": worker_doc_id(&command.pool_id, &command.worker_label), "generation": &command.worker_generation },
            doc! { "$set": { "desired_state": desired } },
        )
        .session(&mut *mongo_session).await?;
    Ok(())
}

#[cfg(test)]
pub async fn apply_command_reports(
    db: &mongodb::Database,
    pool_id: &str,
    worker_label: &str,
    reports: Vec<CommandReport>,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let transaction_worker_label = worker_label.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool_id,
                transaction_worker_label,
                reports,
            ),
            |mongo_session,
             (transaction_db, transaction_pool_id, transaction_worker_label, reports)| {
                Box::pin(async move {
                    let reports = &*reports;
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    let worker_label = transaction_worker_label.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        apply_command_reports_in_session(
                            db,
                            mongo_session,
                            pool_id,
                            worker_label,
                            reports.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn apply_command_reports_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: &str,
    reports: Vec<CommandReport>,
) -> AppResult<()> {
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, pool_id).await?;

    let worker = get_worker_in_session(db, mongo_session, pool_id, worker_label).await?;
    let pool =
        crate::services::oracle_mutation_service::lookup_pool(db, mongo_session, pool_id, false)
            .await?;
    apply_command_reports_for_worker_in_session(db, mongo_session, &pool, &worker, reports).await
}

pub async fn apply_command_reports_for_worker(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker: &OracleWorker,
    reports: Vec<CommandReport>,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker = worker.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker,
                reports,
            ),
            |mongo_session, (transaction_db, transaction_pool, transaction_worker, reports)| {
                Box::pin(async move {
                    let reports = &*reports;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker = &*transaction_worker;
                    crate::services::api_key_mutation_service::transaction_result(
                        apply_command_reports_for_worker_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker,
                            reports.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn apply_command_reports_for_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker: &OracleWorker,
    reports: Vec<CommandReport>,
) -> AppResult<()> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    enrollment::ensure_current_worker_in_session(db, mongo_session, worker).await?;
    let pool_id = &worker.pool_id;
    let worker_label = &worker.worker_label;
    for report in reports.into_iter().take(16) {
        if !valid_metadata(&report.command_id) {
            return Err(AppError::ValidationError(
                "command_id contains unsupported characters".to_string(),
            ));
        }
        let result_code = optional_metadata(report.result_code, "result_code")?;
        let now = Utc::now();
        let commands = db.collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS);
        let Some(existing) = commands
            .find_one(doc! {
                "_id": &report.command_id,
                "pool_id": pool_id,
                "worker_label": worker_label,
                "worker_generation": &worker.generation,
            })
            .session(&mut *mongo_session)
            .await?
        else {
            continue;
        };
        if matches!(
            existing.status,
            OracleWorkerCommandStatus::Succeeded
                | OracleWorkerCommandStatus::Failed
                | OracleWorkerCommandStatus::Expired
                | OracleWorkerCommandStatus::Cancelled
        ) {
            reconcile_desired_state_in_session(db, mongo_session, &existing).await?;
            continue;
        }
        let updated = commands
            .find_one_and_update(
                doc! {
                    "_id": &report.command_id,
                    "pool_id": pool_id,
                    "worker_label": worker_label,
                    "worker_generation": &worker.generation,
                    "status": "delivered",
                },
                doc! { "$set": {
                    "status": if report.succeeded { "succeeded" } else { "failed" },
                    "result_code": result_code,
                    "completed_at": bson::DateTime::from_chrono(now),
                    "expires_at": bson::DateTime::from_chrono(now + Duration::days(COMMAND_RETENTION_DAYS)),
                    "updated_at": bson::DateTime::from_chrono(now),
                } },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .return_document(ReturnDocument::After)
                    .build(),
            )
            .session(&mut *mongo_session).await?;
        if let Some(updated) = updated {
            reconcile_desired_state_in_session(db, mongo_session, &updated).await?;
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct ForgetOutcome {
    pub commands_removed: u64,
    pub sessions_released: u64,
    pub tasks_released: u64,
}

/// Remove a worker's presence row and command history. Refuses an online
/// worker or one with a task in flight unless `force`. A pool-token worker can
/// re-register; an enrolled worker must enroll again. Session affinity owned by the
/// label is released so follow-ups do not wait out the grace window.
#[cfg(test)]
pub async fn forget_worker(
    db: &mongodb::Database,
    pool: &OraclePool,
    label: &str,
    force: bool,
) -> AppResult<ForgetOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_label = label.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool, transaction_label, force),
            |mongo_session, (transaction_db, transaction_pool, transaction_label, force)| {
                Box::pin(async move {
                    let force = *force;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let label = transaction_label.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        forget_worker_in_session(db, mongo_session, pool, label, force).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn forget_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    label: &str,
    force: bool,
) -> AppResult<ForgetOutcome> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    let worker = get_worker_in_session(db, mongo_session, &pool.id, label).await?;
    management::forget_authorized_worker_in_session(
        db,
        mongo_session,
        pool,
        &worker,
        &pool.user_id,
        force,
    )
    .await
}

/// Withdraw a queued or delivered-but-unexecuted command. A delivered
/// command may already sit in the worker's journal; the worker learns of the
/// cancellation on its next heartbeat and drops it. Commands the worker has
/// already settled cannot be cancelled.
#[cfg(test)]
pub async fn cancel_command(
    db: &mongodb::Database,
    pool_id: &str,
    worker_label: &str,
    command_id: &str,
) -> AppResult<OracleWorkerCommand> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_command_id = command_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool_id,
                transaction_worker_label,
                transaction_command_id,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool_id,
                transaction_worker_label,
                transaction_command_id,
            )| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    let worker_label = transaction_worker_label.as_str();
                    let command_id = transaction_command_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        cancel_command_in_session(
                            db,
                            mongo_session,
                            pool_id,
                            worker_label,
                            command_id,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn cancel_command_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: &str,
    command_id: &str,
) -> AppResult<OracleWorkerCommand> {
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, pool_id).await?;

    let worker = get_worker_in_session(db, mongo_session, pool_id, worker_label).await?;
    let pool =
        crate::services::oracle_mutation_service::lookup_pool(db, mongo_session, pool_id, false)
            .await?;
    management::cancel_worker_command_in_session(
        db,
        mongo_session,
        &pool,
        &worker,
        &pool.user_id,
        command_id,
    )
    .await
}

/// Recently cancelled commands that had already been delivered, so a worker
/// still holding one can drop it. Bounded and short-lived.
#[cfg(test)]
pub async fn recently_cancelled_delivered(
    db: &mongodb::Database,
    pool_id: &str,
    worker_label: &str,
) -> AppResult<Vec<String>> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let transaction_worker_label = worker_label.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool_id,
                transaction_worker_label,
            ),
            |mongo_session, (transaction_db, transaction_pool_id, transaction_worker_label)| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    let worker_label = transaction_worker_label.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        recently_cancelled_delivered_in_session(
                            db,
                            mongo_session,
                            pool_id,
                            worker_label,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn recently_cancelled_delivered_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: &str,
) -> AppResult<Vec<String>> {
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, pool_id).await?;

    let worker = get_worker_in_session(db, mongo_session, pool_id, worker_label).await?;
    let pool =
        crate::services::oracle_mutation_service::lookup_pool(db, mongo_session, pool_id, false)
            .await?;
    recently_cancelled_delivered_for_worker_in_session(db, mongo_session, &pool, &worker).await
}

pub async fn recently_cancelled_delivered_for_worker(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker: &OracleWorker,
) -> AppResult<Vec<String>> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker = worker.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool, transaction_worker),
            |mongo_session, (transaction_db, transaction_pool, transaction_worker)| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker = &*transaction_worker;
                    crate::services::api_key_mutation_service::transaction_result(
                        recently_cancelled_delivered_for_worker_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn recently_cancelled_delivered_for_worker_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker: &OracleWorker,
) -> AppResult<Vec<String>> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    enrollment::ensure_current_worker_in_session(db, mongo_session, worker).await?;
    let pool_id = &worker.pool_id;
    let worker_label = &worker.worker_label;
    let since = Utc::now() - Duration::hours(COMMAND_DEADLINE_HOURS);
    let commands: Vec<OracleWorkerCommand> = db
        .collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
        .find(doc! {
            "pool_id": pool_id,
            "worker_label": worker_label,
            "worker_generation": &worker.generation,
            "status": "cancelled",
            "delivery_count": { "$gt": 0 },
            "completed_at": { "$gt": bson::DateTime::from_chrono(since) },
        })
        .with_options(FindOptions::builder().limit(16).build())
        .session(&mut *mongo_session)
        .await?
        .stream(&mut *mongo_session)
        .try_collect()
        .await?;
    Ok(commands.into_iter().map(|command| command.id).collect())
}

#[cfg(test)]
pub async fn list_commands(
    db: &mongodb::Database,
    pool_id: &str,
    worker_label: Option<&str>,
) -> AppResult<Vec<OracleWorkerCommand>> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let transaction_worker_label = worker_label.map(str::to_owned);
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool_id,
                transaction_worker_label,
            ),
            |mongo_session, (transaction_db, transaction_pool_id, transaction_worker_label)| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    let worker_label = transaction_worker_label.as_deref();
                    crate::services::api_key_mutation_service::transaction_result(
                        list_commands_in_session(db, mongo_session, pool_id, worker_label).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn list_commands_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    worker_label: Option<&str>,
) -> AppResult<Vec<OracleWorkerCommand>> {
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, pool_id).await?;

    expire_stale_commands_in_session(db, mongo_session, pool_id, worker_label).await?;
    let mut filter = doc! { "pool_id": pool_id };
    if let Some(label) = worker_label {
        filter.insert("worker_label", label);
    }
    Ok(db
        .collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
        .find(filter)
        .with_options(
            FindOptions::builder()
                .sort(doc! { "created_at": -1 })
                .limit(100)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?
        .stream(&mut *mongo_session)
        .try_collect()
        .await?)
}

pub async fn allocate_worker_for_manager(
    db: &mongodb::Database,
    actor_user_id: &str,
    pool: &OraclePool,
    requested_label: Option<&str>,
) -> AppResult<AllocatedWorker> {
    let transaction_db = db.clone();
    let transaction_actor_user_id = actor_user_id.to_owned();
    let transaction_pool = pool.clone();
    let transaction_requested_label = requested_label.map(str::to_owned);
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_actor_user_id,
                transaction_pool,
                transaction_requested_label,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_actor_user_id,
                transaction_pool,
                transaction_requested_label,
            )| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let actor_user_id = transaction_actor_user_id.as_str();
                    let pool = &*transaction_pool;
                    let requested_label = transaction_requested_label.as_deref();
                    let result = async {
                        crate::services::oracle_mutation_service::lock_manager(
                            db,
                            mongo_session,
                            actor_user_id,
                            &pool.user_id,
                        )
                        .await?;
                        allocate_worker_in_session(db, mongo_session, pool, requested_label).await
                    }
                    .await;
                    crate::services::api_key_mutation_service::transaction_result(result)
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

/// Use the production command uniqueness constraints in Oracle regression fixtures.
#[cfg(test)]
pub(crate) async fn ensure_test_command_indexes(db: &mongodb::Database) {
    use mongodb::{IndexModel, options::IndexOptions};
    for (keys, partial) in [
        (
            doc! {"pool_id":1,"worker_label":1,"status":1},
            doc! {"status":"delivered"},
        ),
        (
            doc! {"snapshot_id":1,"worker_label":1},
            doc! {"snapshot_id":{"$type":"string"}},
        ),
    ] {
        db.collection::<Document>(ORACLE_WORKER_COMMANDS)
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(partial)
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::oracle_pool::OraclePoolVisibility;
    use crate::test_utils::connect_test_database;
    use mongodb::{IndexModel, options::IndexOptions};

    #[tokio::test]
    async fn oracle_presence_cooldown_preserves_detail_and_blocks_claims() {
        let Some(db) = connect_test_database("oracle_cooldown").await else {
            return;
        };
        let pool = pool(&db).await;
        let detail = "usage_limit_reached@waiting_response";
        let input = |seconds| WorkerPresenceInput {
            worker_label: "limited".to_string(),
            last_error: Some(detail.to_string()),
            cooldown_remaining_secs: Some(seconds),
            ..Default::default()
        };
        let worker = report_presence(&db, &pool, input(900)).await.unwrap();
        assert_eq!(worker.last_error.as_deref(), Some(detail));
        assert!(worker.cooldown_until.unwrap() > Utc::now() + Duration::minutes(14));
        assert!(!accepts_new_tasks(&db, &pool.id, "limited").await.unwrap());
        assert!(report_presence(&db, &pool, input(86401)).await.is_err());
        let cleared = report_presence(&db, &pool, input(0)).await.unwrap();
        assert!(cleared.cooldown_until.is_none());
        assert!(accepts_new_tasks(&db, &pool.id, "limited").await.unwrap());
        db.drop().await.unwrap();
    }

    async fn pool(db: &mongodb::Database) -> OraclePool {
        ensure_test_command_indexes(db).await;
        let now = Utc::now();
        let pool = OraclePool {
            deleted_at: None,
            lifecycle_version: 0,
            installation_epoch: 0,
            deletion_cleanup_pending: false,
            require_model_match: true,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            slug: format!("worker-test-{}", uuid::Uuid::new_v4()),
            name: "Worker test".to_string(),
            description: None,
            visibility: OraclePoolVisibility::Private,
            worker_token_hash: "a".repeat(64),
            chatgpt_project_url: None,
            default_model_label: None,
            allow_extract: false,
            max_workers: 2,
            max_queue_length: 10,
            per_user_max_inflight: 2,
            task_timeout_secs: 60,
            is_active: true,
            created_at: now,
            updated_at: now,
        };
        db.collection::<OraclePool>(crate::models::oracle_pool::COLLECTION_NAME)
            .insert_one(&pool)
            .await
            .unwrap();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &pool.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn online_worker_counts_use_the_recency_window_per_pool() {
        let Some(db) = connect_test_database("oracle_worker_online_counts").await else {
            return;
        };
        let busy = pool(&db).await;
        let idle = pool(&db).await;
        let fresh = allocate_worker(&db, &busy, None).await.unwrap().worker;
        let stale = allocate_worker(&db, &busy, None).await.unwrap().worker;
        report_presence(
            &db,
            &busy,
            WorkerPresenceInput {
                worker_label: fresh.worker_label.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        db.collection::<Document>(ORACLE_WORKERS)
            .update_one(
                doc! { "_id": worker_doc_id(&busy.id, &stale.worker_label) },
                doc! { "$set": { "last_seen_at": bson::DateTime::from_chrono(
                    Utc::now() - Duration::seconds(600)
                ) } },
            )
            .await
            .unwrap();

        let counts = count_online_workers_by_pool(&db, &[busy.id.clone(), idle.id.clone()], 120)
            .await
            .unwrap();
        assert_eq!(counts.get(&busy.id).copied(), Some(1));
        assert_eq!(counts.get(&idle.id), None);
        assert_eq!(count_online_workers(&db, &busy.id, 120).await.unwrap(), 1);
        assert_eq!(count_online_workers(&db, &idle.id, 120).await.unwrap(), 0);
        assert_eq!(count_online_workers(&db, &busy.id, 900).await.unwrap(), 2);
        assert!(
            count_online_workers_by_pool(&db, &[], 120)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn allocation_is_unique_and_command_delivery_is_at_least_once() {
        let Some(db) = connect_test_database("oracle_worker_commands").await else {
            return;
        };
        let pool = pool(&db).await;
        let first = allocate_worker(&db, &pool, None).await.unwrap().worker;
        let second = allocate_worker(&db, &pool, None).await.unwrap().worker;
        assert_ne!(first.worker_label, second.worker_label);

        let worker = report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: first.worker_label.clone(),
                capabilities: vec!["commands_v1".to_string(), "upgrade_v1".to_string()],
                logged_in: Some(true),
                chrome_alive: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(worker.logged_in, Some(true));

        let command = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &first.worker_label,
            OracleWorkerCommandKind::Drain,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(
            !accepts_new_tasks(&db, &pool.id, &first.worker_label)
                .await
                .unwrap()
        );

        let capabilities = vec!["commands_v1".to_string()];
        let delivered = deliver_next_command(&db, &pool.id, &first.worker_label, &capabilities)
            .await
            .unwrap()
            .expect("command delivery");
        assert_eq!(delivered.id, command.id);
        assert_eq!(delivered.delivery_count, 1);

        db.collection::<Document>(ORACLE_WORKER_COMMANDS)
            .update_one(
                doc! { "_id": &command.id },
                doc! { "$set": { "delivery_lease_expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1)) } },
            )
            .await
            .unwrap();
        let redelivered = deliver_next_command(&db, &pool.id, &first.worker_label, &capabilities)
            .await
            .unwrap()
            .expect("redelivery");
        assert_eq!(redelivered.id, command.id);
        assert_eq!(redelivered.delivery_count, 2);

        apply_command_reports(
            &db,
            &pool.id,
            &first.worker_label,
            vec![CommandReport {
                command_id: command.id.clone(),
                succeeded: true,
                result_code: Some("drained".to_string()),
            }],
        )
        .await
        .unwrap();
        apply_command_reports(
            &db,
            &pool.id,
            &first.worker_label,
            vec![CommandReport {
                command_id: command.id.clone(),
                succeeded: true,
                result_code: Some("drained".to_string()),
            }],
        )
        .await
        .unwrap();
        let commands = list_commands(&db, &pool.id, Some(&first.worker_label))
            .await
            .unwrap();
        assert_eq!(commands[0].status, OracleWorkerCommandStatus::Succeeded);
        assert_eq!(commands[0].result_code.as_deref(), Some("drained"));
        assert!(
            !accepts_new_tasks(&db, &pool.id, &first.worker_label)
                .await
                .unwrap()
        );

        let resume = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &first.worker_label,
            OracleWorkerCommandKind::Resume,
            None,
            None,
        )
        .await
        .unwrap();
        deliver_next_command(&db, &pool.id, &first.worker_label, &capabilities)
            .await
            .unwrap()
            .expect("resume delivery");
        apply_command_reports(
            &db,
            &pool.id,
            &first.worker_label,
            vec![
                CommandReport {
                    command_id: uuid::Uuid::new_v4().to_string(),
                    succeeded: true,
                    result_code: Some("stale_report".to_string()),
                },
                CommandReport {
                    command_id: resume.id,
                    succeeded: true,
                    result_code: Some("resumed".to_string()),
                },
            ],
        )
        .await
        .unwrap();
        assert!(
            accepts_new_tasks(&db, &pool.id, &first.worker_label)
                .await
                .unwrap()
        );

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn commands_require_advertised_capability() {
        let Some(db) = connect_test_database("oracle_worker_capability").await else {
            return;
        };
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, None).await.unwrap().worker;
        let error = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Restart,
            None,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            AppError::OracleWorkerCapabilityUnsupported(_)
        ));
        db.drop().await.ok();
    }

    #[tokio::test]
    async fn pool_wide_expiry_reconciles_worker_desired_state() {
        let Some(db) = connect_test_database("oracle_worker_pool_expiry").await else {
            return;
        };
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, None).await.unwrap().worker;
        report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: worker.worker_label.clone(),
                capabilities: vec!["commands_v1".to_string()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let command = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Restart,
            None,
            None,
        )
        .await
        .unwrap();
        db.collection::<Document>(ORACLE_WORKER_COMMANDS)
            .update_one(
                doc! { "_id": &command.id },
                doc! { "$set": {
                    "deadline_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1)),
                } },
            )
            .await
            .unwrap();

        list_commands(&db, &pool.id, None).await.unwrap();

        assert!(
            accepts_new_tasks(&db, &pool.id, &worker.worker_label)
                .await
                .unwrap()
        );
        db.drop().await.ok();
    }

    #[tokio::test]
    async fn allocated_label_binds_to_one_installation() {
        let Some(db) = connect_test_database("oracle_worker_instance_binding").await else {
            return;
        };
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, None).await.unwrap().worker;
        ensure_instance_matches(&db, &pool, &worker.worker_label, Some("install-a"))
            .await
            .unwrap();
        ensure_instance_matches(&db, &pool, &worker.worker_label, Some("install-a"))
            .await
            .unwrap();
        let mismatch = ensure_instance_matches(&db, &pool, &worker.worker_label, Some("install-b"))
            .await
            .unwrap_err();
        assert!(matches!(
            mismatch,
            AppError::OracleWorkerLabelUnavailable(_)
        ));
        let missing = ensure_instance_matches(&db, &pool, &worker.worker_label, None)
            .await
            .unwrap_err();
        assert!(matches!(missing, AppError::OracleWorkerLabelUnavailable(_)));
        db.drop().await.ok();
    }

    #[tokio::test]
    async fn delivery_rechecks_command_specific_capability() {
        let Some(db) = connect_test_database("oracle_worker_delivery_capability").await else {
            return;
        };
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, None).await.unwrap().worker;
        report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: worker.worker_label.clone(),
                capabilities: vec!["commands_v1".to_string(), "upgrade_v1".to_string()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Upgrade,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(
            deliver_next_command(
                &db,
                &pool.id,
                &worker.worker_label,
                &["commands_v1".to_string()],
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(
            deliver_next_command(
                &db,
                &pool.id,
                &worker.worker_label,
                &["commands_v1".to_string(), "upgrade_v1".to_string()],
            )
            .await
            .unwrap()
            .is_some()
        );
        db.drop().await.ok();
    }

    #[tokio::test]
    async fn only_one_command_can_be_delivered_per_worker() {
        let Some(db) = connect_test_database("oracle_worker_command_slot").await else {
            return;
        };
        db.collection::<Document>(ORACLE_WORKER_COMMANDS)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "pool_id": 1, "worker_label": 1, "status": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! { "status": "delivered" })
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, None).await.unwrap().worker;
        report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: worker.worker_label.clone(),
                capabilities: vec!["commands_v1".to_string()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let first = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Drain,
            None,
            None,
        )
        .await
        .unwrap();
        let second = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::RelaunchBrowser,
            None,
            None,
        )
        .await
        .unwrap();
        let capabilities = vec!["commands_v1".to_string()];
        let delivered = deliver_next_command(&db, &pool.id, &worker.worker_label, &capabilities)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivered.id, first.id);
        assert!(
            deliver_next_command(&db, &pool.id, &worker.worker_label, &capabilities,)
                .await
                .unwrap()
                .is_none()
        );
        apply_command_reports(
            &db,
            &pool.id,
            &worker.worker_label,
            vec![CommandReport {
                command_id: first.id,
                succeeded: true,
                result_code: Some("drained".to_string()),
            }],
        )
        .await
        .unwrap();
        let delivered = deliver_next_command(&db, &pool.id, &worker.worker_label, &capabilities)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivered.id, second.id);
        db.drop().await.ok();
    }
    #[tokio::test]
    async fn requested_label_is_created_adopted_or_refused() {
        let Some(db) = connect_test_database("oracle_worker_requested_label").await else {
            return;
        };
        let pool = pool(&db).await;
        let created = allocate_worker(&db, &pool, Some("share-account-8"))
            .await
            .unwrap();
        assert_eq!(created.worker.worker_label, "share-account-8");
        assert!(!created.adopted);

        // Unbound (never heartbeated with an installation) rows can be adopted.
        let adopted = allocate_worker(&db, &pool, Some("share-account-8"))
            .await
            .unwrap();
        assert!(adopted.adopted);
        assert!(adopted.worker.provisioned_at.is_some());

        // A legacy presence row (created by polling, no instance) is adoptable too.
        report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: "share_account_9".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let legacy = allocate_worker(&db, &pool, Some("share_account_9"))
            .await
            .unwrap();
        assert!(legacy.adopted);

        // Once bound to an installation the label is refused.
        ensure_instance_matches(&db, &pool, "share-account-8", Some("install-a"))
            .await
            .unwrap();
        let refused = allocate_worker(&db, &pool, Some("share-account-8"))
            .await
            .unwrap_err();
        assert!(matches!(refused, AppError::OracleWorkerLabelUnavailable(_)));

        let invalid = allocate_worker(&db, &pool, Some("bad label!"))
            .await
            .unwrap_err();
        assert!(matches!(invalid, AppError::ValidationError(_)));
        db.drop().await.ok();
    }
    #[tokio::test]
    async fn forget_refuses_online_workers_unless_forced_and_cleans_up() {
        let Some(db) = connect_test_database("oracle_worker_forget").await else {
            return;
        };
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, Some("stale-1"))
            .await
            .unwrap()
            .worker;
        report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: worker.worker_label.clone(),
                capabilities: vec!["commands_v1".to_string()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Drain,
            None,
            None,
        )
        .await
        .unwrap();

        let refused = forget_worker(&db, &pool, &worker.worker_label, false)
            .await
            .unwrap_err();
        assert!(matches!(refused, AppError::Conflict(_)));

        let outcome = forget_worker(&db, &pool, &worker.worker_label, true)
            .await
            .unwrap();
        assert_eq!(outcome.commands_removed, 1);
        assert!(
            list_commands(&db, &pool.id, Some(&worker.worker_label))
                .await
                .unwrap()
                .is_empty()
        );
        let gone = get_worker(&db, &pool.id, &worker.worker_label)
            .await
            .unwrap_err();
        assert!(matches!(gone, AppError::OracleWorkerNotFound(_)));

        // A stale (offline) worker is forgotten without force.
        let stale = allocate_worker(&db, &pool, Some("stale-2"))
            .await
            .unwrap()
            .worker;
        forget_worker(&db, &pool, &stale.worker_label, false)
            .await
            .unwrap();
        db.drop().await.ok();
    }
    #[tokio::test]
    async fn cancel_withdraws_queued_and_delivered_commands() {
        let Some(db) = connect_test_database("oracle_worker_cancel").await else {
            return;
        };
        let pool = pool(&db).await;
        let worker = allocate_worker(&db, &pool, Some("cancel-1"))
            .await
            .unwrap()
            .worker;
        report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: worker.worker_label.clone(),
                capabilities: vec!["commands_v1".to_string(), "upgrade_v1".to_string()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let queued = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Upgrade,
            None,
            Some(("v".to_string(), "a".repeat(64))),
        )
        .await
        .unwrap();
        assert!(
            !accepts_new_tasks(&db, &pool.id, &worker.worker_label)
                .await
                .unwrap()
        );
        let cancelled = cancel_command(&db, &pool.id, &worker.worker_label, &queued.id)
            .await
            .unwrap();
        assert_eq!(cancelled.status, OracleWorkerCommandStatus::Cancelled);
        assert!(
            accepts_new_tasks(&db, &pool.id, &worker.worker_label)
                .await
                .unwrap()
        );
        // A cancelled queued command is never delivered.
        let capabilities = vec!["commands_v1".to_string(), "upgrade_v1".to_string()];
        assert!(
            deliver_next_command(&db, &pool.id, &worker.worker_label, &capabilities)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            recently_cancelled_delivered(&db, &pool.id, &worker.worker_label)
                .await
                .unwrap()
                .is_empty()
        );
        let again = cancel_command(&db, &pool.id, &worker.worker_label, &queued.id)
            .await
            .unwrap_err();
        assert!(matches!(again, AppError::Conflict(_)));

        // A delivered command can still be withdrawn; the worker hears via heartbeat.
        let delivered = enqueue_command(
            &db,
            &pool.id,
            &pool.user_id,
            &worker.worker_label,
            OracleWorkerCommandKind::Restart,
            None,
            None,
        )
        .await
        .unwrap();
        deliver_next_command(&db, &pool.id, &worker.worker_label, &capabilities)
            .await
            .unwrap()
            .expect("delivery");
        cancel_command(&db, &pool.id, &worker.worker_label, &delivered.id)
            .await
            .unwrap();
        assert_eq!(
            recently_cancelled_delivered(&db, &pool.id, &worker.worker_label)
                .await
                .unwrap(),
            vec![delivered.id.clone()]
        );
        // A late success report for a cancelled command is ignored.
        apply_command_reports(
            &db,
            &pool.id,
            &worker.worker_label,
            vec![CommandReport {
                command_id: delivered.id.clone(),
                succeeded: true,
                result_code: Some("restarting".to_string()),
            }],
        )
        .await
        .unwrap();
        let listed = list_commands(&db, &pool.id, Some(&worker.worker_label))
            .await
            .unwrap();
        assert!(
            listed
                .iter()
                .all(|c| c.status == OracleWorkerCommandStatus::Cancelled)
        );
        let missing = cancel_command(&db, &pool.id, &worker.worker_label, "nope")
            .await
            .unwrap_err();
        assert!(matches!(missing, AppError::OracleWorkerCommandNotFound(_)));
        db.drop().await.ok();
    }

    #[tokio::test]
    async fn oracle_command_expiry_is_bounded_and_never_delivers_dead_backlog() {
        let db =
            crate::test_utils::connect_transaction_test_database("oracle_command_expiry_batches")
                .await;
        let pool = pool(&db).await;
        let worker = report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: "expiry".into(),
                capabilities: vec!["commands_v1".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let live = enqueue_worker_command(
            &db,
            &pool,
            &worker,
            &pool.user_id,
            OracleWorkerCommandKind::Drain,
            None,
            None,
        )
        .await
        .unwrap();
        let count = COMMAND_EXPIRY_BATCH_SIZE as usize + 3;
        let mut backlog: Vec<_> = (0..count)
            .map(|i| {
                let mut command = live.clone();
                command.id = format!("expired-{i:03}");
                command.deadline_at = Utc::now() - Duration::hours(1);
                command
            })
            .collect();
        let mut exhausted = live.clone();
        exhausted.id = "exhausted".into();
        exhausted.delivery_count = MAX_COMMAND_DELIVERIES;
        backlog.push(exhausted);
        let commands = db.collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS);
        commands.insert_many(backlog).await.unwrap();
        list_worker_commands(&db, &pool, &worker, &pool.user_id)
            .await
            .unwrap();
        assert_eq!(
            commands
                .count_documents(doc! {"status":"expired"})
                .await
                .unwrap(),
            COMMAND_EXPIRY_BATCH_SIZE as u64
        );
        let delivered = deliver_next_command_for_worker(&db, &pool, &worker, &worker.capabilities)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivered.id, live.id);
        assert_eq!(
            commands
                .count_documents(doc! {"status":"expired"})
                .await
                .unwrap(),
            (count + 1) as u64
        );
        assert_eq!(
            commands
                .find_one(doc! {"_id":"exhausted"})
                .await
                .unwrap()
                .unwrap()
                .result_code
                .as_deref(),
            Some("delivery_exhausted")
        );
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn oracle_poolwide_expiry_reconciles_only_bounded_affected_workers_and_drains() {
        let db =
            crate::test_utils::connect_transaction_test_database("oracle_expiry_reconcile_batches")
                .await;
        let pool = pool(&db).await;
        let template = report_presence(
            &db,
            &pool,
            WorkerPresenceInput {
                worker_label: "template".into(),
                capabilities: vec!["commands_v1".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let command = enqueue_worker_command(
            &db,
            &pool,
            &template,
            &pool.user_id,
            OracleWorkerCommandKind::Drain,
            None,
            None,
        )
        .await
        .unwrap();
        db.collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
            .delete_one(doc! {"_id": &command.id})
            .await
            .unwrap();
        let count = COMMAND_EXPIRY_BATCH_SIZE as usize + 3;
        let mut workers = Vec::new();
        let mut commands = Vec::new();
        for index in 0..count {
            let label = format!("backlog-{index:03}");
            let mut worker = template.clone();
            worker.id = worker_doc_id(&pool.id, &label);
            worker.worker_label = label.clone();
            worker.desired_state = OracleWorkerDesiredState::Draining;
            workers.push(worker);
            let mut overdue = command.clone();
            overdue.id = format!("overdue-{index:03}");
            overdue.worker_label = label;
            overdue.deadline_at = Utc::now() - Duration::hours(1);
            commands.push(overdue);
        }
        db.collection::<OracleWorker>(ORACLE_WORKERS)
            .insert_many(workers)
            .await
            .unwrap();
        db.collection::<OracleWorkerCommand>(ORACLE_WORKER_COMMANDS)
            .insert_many(commands)
            .await
            .unwrap();
        for expected in [COMMAND_EXPIRY_BATCH_SIZE as u64, count as u64] {
            list_commands(&db, &pool.id, None).await.unwrap();
            assert_eq!(
                db.collection::<Document>(ORACLE_WORKERS)
                    .count_documents(
                        doc! {"worker_label":{"$regex":"^backlog-"},"desired_state":"active"}
                    )
                    .await
                    .unwrap(),
                expected
            );
            assert_eq!(
                db.collection::<Document>(ORACLE_WORKER_COMMANDS)
                    .count_documents(doc! {"status":"expired"})
                    .await
                    .unwrap(),
                expected
            );
        }
        // Unrelated draining inventory is not scanned or rewritten by expiry.
        assert_eq!(
            get_worker(&db, &pool.id, "template")
                .await
                .unwrap()
                .desired_state,
            OracleWorkerDesiredState::Draining
        );
        db.drop().await.unwrap();
    }
}

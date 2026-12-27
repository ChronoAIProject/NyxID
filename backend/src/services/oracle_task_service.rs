//! Oracle task queue: submit / claim / heartbeat / result, all backed by
//! MongoDB so any backend instance can serve any request (no in-memory
//! queue, no sticky routing).
//!
//! Lifecycle: `queued` → atomic claim (`find_one_and_update`, FIFO by
//! `created_at`) → `dispatched` with a lease → terminal
//! (`completed` / `failed` / `cancelled`). Worker heartbeats refresh the
//! lease; expired leases are lazily requeued on the next claim, where the
//! original `created_at` puts the task back at the front of the FIFO —
//! the Mongo equivalent of the local oracle server's `appendleft`.
//!
//! Prompt and response bodies are stored only on the task document
//! (TTL-expired via `expires_at`); tracing and audit events stay
//! metadata-only.
//!
//! Billing policy: the Oracle relay is exempt from `usage_meter` billing
//! because it relays work to user-supplied browser workers. NyxID stores and
//! dispatches queue data here, but does not supply downstream model
//! credentials, tokens, or paid compute on this path.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{Document, doc};
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};

use crate::errors::{AppError, AppResult};
use crate::models::oracle_pool::OraclePool;
use crate::models::oracle_session::{COLLECTION_NAME as ORACLE_SESSIONS, OracleSession};
use crate::models::oracle_task::{
    COLLECTION_NAME as ORACLE_TASKS, DEFAULT_ORACLE_TASK_MAX_RETRIES, OracleFile, OracleImage,
    OracleTask, OracleTaskStatus,
};
use crate::models::oracle_worker::{
    COLLECTION_NAME as ORACLE_WORKERS, OracleWorker, worker_doc_id,
};
use crate::services::oracle_pool_service;

pub const MAX_PROMPT_CHARS: usize = 512_000;
pub const MAX_PDF_BASE64_BYTES: usize = 12_000_000;
pub const MAX_RESPONSE_CHARS: usize = 2_000_000;
/// Result-image caps (server-authoritative; the worker self-caps lower).
/// Decoded-byte totals are kept comfortably below the 16 MiB worker body
/// cap (base64 inflates ~33%) and the 16 MB MongoDB document ceiling.
pub const MAX_RESULT_IMAGES: usize = 8;
pub const MAX_RESULT_IMAGE_BYTES: usize = 8_000_000;
pub const MAX_RESULT_IMAGES_TOTAL_BYTES: usize = 9 * 1024 * 1024;
pub const MAX_RESULT_FILES: usize = 8;
pub const MAX_RESULT_FILE_BYTES: usize = 8_000_000;
pub const MAX_RESULT_FILES_TOTAL_BYTES: usize = 9 * 1024 * 1024;
pub const MAX_RESULT_ARTIFACTS_TOTAL_BYTES: usize = 9 * 1024 * 1024;
const MAX_IMAGE_MIME_LEN: usize = 128;
const MAX_IMAGE_NAME_LEN: usize = 256;
const MAX_FILE_MIME_LEN: usize = 256;
const MAX_FILE_NAME_LEN: usize = 128;
const MAX_TAG_LEN: usize = 128;
const MAX_MODEL_LABEL_LEN: usize = 128;
const MAX_CLIENT_REF_LEN: usize = 128;
const MAX_PDF_NAME_LEN: usize = 256;
const MAX_PROJECT_URL_LEN: usize = 2048;
const MAX_PHASE_LEN: usize = 80;
const MAX_PHASE_DETAIL_LEN: usize = 500;
const MAX_URL_LEN: usize = 2048;
const MAX_WORKER_LABEL_LEN: usize = 64;
const MAX_CAPACITY_REROUTES: u32 = 20;
const WORKER_CAPACITY_FAILURES: &[&str] = &["usage_limit_reached", "model_unavailable"];
const WORKER_INFRASTRUCTURE_FAILURES: &[&str] = &["browser_recovery_exhausted"];

/// Workers polling within this window count as "active" in pool status.
const TASK_MAINTENANCE_BATCH_SIZE: i64 = 16;

pub const WORKER_RECENT_SECS: i64 = 120;
/// Billing policy marker for the oracle relay (#1155): user-supplied browser
/// capacity is exempt from platform metering. Only asserted from the test module.
#[cfg(test)]
pub const ORACLE_RELAY_BILLING_POLICY: &str = "exempt_user_supplied_browser_capacity";

#[derive(Debug, Clone)]
pub struct SubmitterIdentity {
    pub user_id: String,
    pub api_key_id: Option<String>,
    pub api_key_name: Option<String>,
}

#[derive(Default, Clone)]
pub struct SubmitTaskInput {
    pub prompt: String,
    pub model_label: Option<String>,
    pub require_model_match: Option<bool>,
    pub project_url: Option<String>,
    pub tag: Option<String>,
    /// Three-state, mirroring the local oracle protocol:
    /// - `None`: single-shot task, no session.
    /// - `Some("")`: open a new session; the minted id is returned.
    /// - `Some(id)`: continue an existing session (must be open and owned
    ///   by the submitter).
    pub conversation_id: Option<String>,
    pub pdf_base64: Option<String>,
    pub pdf_name: Option<String>,
    pub attachment_base64: Option<String>,
    pub attachment_name: Option<String>,
    pub client_ref: Option<String>,
}

pub struct SubmitOutcome {
    pub task: OracleTask,
    pub queue_position: u64,
    /// True when an identical `client_ref` resubmit was deduplicated.
    pub deduplicated: bool,
}

#[derive(serde::Deserialize)]
pub struct TranscriptTurn {
    pub role: String,
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub enum TranscriptOutcome {
    Imported { pairs: usize },
    Ignored,
}

pub(crate) fn validate_submit_input(input: &SubmitTaskInput) -> AppResult<()> {
    if input.prompt.trim().is_empty() {
        return Err(AppError::ValidationError("prompt is required".to_string()));
    }
    if input.prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(AppError::OraclePayloadTooLarge(format!(
            "prompt exceeds {MAX_PROMPT_CHARS} chars"
        )));
    }
    if let Some(pdf) = &input.pdf_base64 {
        if pdf.len() > MAX_PDF_BASE64_BYTES {
            return Err(AppError::OraclePayloadTooLarge(format!(
                "pdf_base64 exceeds {MAX_PDF_BASE64_BYTES} bytes"
            )));
        }
        if input
            .pdf_name
            .as_deref()
            .is_none_or(|n| n.trim().is_empty())
        {
            return Err(AppError::ValidationError(
                "pdf_name is required when pdf_base64 is set".to_string(),
            ));
        }
    }
    if input
        .pdf_name
        .as_deref()
        .is_some_and(|n| n.len() > MAX_PDF_NAME_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "pdf_name exceeds {MAX_PDF_NAME_LEN} chars"
        )));
    }
    if let Some(attachment) = &input.attachment_base64 {
        if attachment.len() > MAX_PDF_BASE64_BYTES {
            return Err(AppError::OraclePayloadTooLarge(format!(
                "attachment_base64 exceeds {MAX_PDF_BASE64_BYTES} bytes"
            )));
        }
        if input
            .attachment_name
            .as_deref()
            .is_none_or(|n| n.trim().is_empty())
        {
            return Err(AppError::ValidationError(
                "attachment_name is required when attachment_base64 is set".to_string(),
            ));
        }
    }
    if input
        .attachment_name
        .as_deref()
        .is_some_and(|n| n.len() > MAX_PDF_NAME_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "attachment_name exceeds {MAX_PDF_NAME_LEN} chars"
        )));
    }
    if input.tag.as_deref().is_some_and(|t| t.len() > MAX_TAG_LEN) {
        return Err(AppError::ValidationError(format!(
            "tag exceeds {MAX_TAG_LEN} chars"
        )));
    }
    if input
        .model_label
        .as_deref()
        .is_some_and(|m| m.len() > MAX_MODEL_LABEL_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "model exceeds {MAX_MODEL_LABEL_LEN} chars"
        )));
    }
    if input
        .client_ref
        .as_deref()
        .is_some_and(|c| c.is_empty() || c.len() > MAX_CLIENT_REF_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "client_ref must be 1-{MAX_CLIENT_REF_LEN} chars"
        )));
    }
    if let Some(project_url) = &input.project_url
        && (!project_url.starts_with("https://") || project_url.len() > MAX_PROJECT_URL_LEN)
    {
        return Err(AppError::ValidationError(
            "project_url must start with https:// and be at most 2048 chars".to_string(),
        ));
    }
    Ok(())
}

fn mint_conversation_id() -> String {
    format!("conv_{}", hex::encode(crate::crypto::random_bytes::<8>()))
}

pub(super) async fn count_tasks_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    filter: Document,
) -> AppResult<u64> {
    Ok(db
        .collection::<OracleTask>(ORACLE_TASKS)
        .count_documents(filter)
        .session(&mut *mongo_session)
        .await?)
}

/// Enqueue a task. The caller has already resolved the pool and passed the
/// visibility gate (`oracle_pool_service::ensure_can_submit`).
pub async fn submit_task(
    db: &mongodb::Database,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
    input: SubmitTaskInput,
) -> AppResult<SubmitOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_submitter = submitter.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_submitter,
                input,
            ),
            |mongo_session, (transaction_db, transaction_pool, transaction_submitter, input)| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let submitter = &*transaction_submitter;
                    crate::services::api_key_mutation_service::transaction_result(
                        submit_task_in_session(db, mongo_session, pool, submitter, input.clone())
                            .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn submit_task_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
    input: SubmitTaskInput,
) -> AppResult<SubmitOutcome> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    crate::services::oracle_mutation_service::lock_submitter(
        db,
        mongo_session,
        &submitter.user_id,
        pool,
    )
    .await?;

    validate_submit_input(&input)?;
    if let Some(client_ref) = &input.client_ref
        && let Some(existing) = db.collection::<OracleTask>(ORACLE_TASKS).find_one(doc! {"pool_id": &pool.id, "submitter_user_id": &submitter.user_id, "client_ref": client_ref}).session(&mut *mongo_session).await? {
            let queue_position = queue_position_in_session(db, mongo_session, &existing).await?;
            return Ok(SubmitOutcome {task:existing, queue_position, deduplicated:true});
    }
    enforce_submit_quotas_in_session(db, mongo_session, pool, submitter).await?;

    // Session resolution (three-state conversation_id).
    let now = Utc::now();
    let (conversation_id, is_followup, required_worker_label) =
        match input.conversation_id.as_deref() {
            None => (None, false, None),
            Some("") => {
                let conv_id = mint_conversation_id();
                let session = OracleSession {
                    id: conv_id.clone(),
                    pool_id: pool.id.clone(),
                    owner_user_id: submitter.user_id.clone(),
                    origin: "nyxid".to_string(),
                    api_key_id: submitter.api_key_id.clone(),
                    tag: input.tag.clone(),
                    chatgpt_url: None,
                    owner_worker_label: None,
                    turn_count: 0,
                    last_task_id: None,
                    closed_at: None,
                    created_at: now,
                    updated_at: now,
                };
                db.collection::<OracleSession>(ORACLE_SESSIONS)
                    .insert_one(&session)
                    .session(&mut *mongo_session)
                    .await?;
                (Some(conv_id), false, None)
            }
            Some(conv_id) => {
                let session = db
                    .collection::<OracleSession>(ORACLE_SESSIONS)
                    .find_one(doc! { "_id": conv_id })
                    .session(&mut *mongo_session)
                    .await?
                    .ok_or_else(|| AppError::OracleSessionNotFound(conv_id.to_string()))?;
                if session.closed_at.is_some() {
                    return Err(AppError::OracleSessionClosed(conv_id.to_string()));
                }
                if session.pool_id != pool.id {
                    return Err(AppError::ValidationError(
                        "conversation belongs to a different pool".to_string(),
                    ));
                }
                if session.owner_user_id != submitter.user_id {
                    return Err(AppError::Forbidden(
                        "only the session owner can continue it".to_string(),
                    ));
                }
                // Pin the follow-up to the account that owns this
                // conversation (stamped on its first result). Fresh sessions
                // with no owner yet stay unpinned.
                (
                    Some(conv_id.to_string()),
                    session.turn_count > 0,
                    session.owner_worker_label.clone(),
                )
            }
        };

    let task = OracleTask {
        failure_detail: None,
        observed_model_switcher: None,
        observed_model_effort: None,
        require_model_match: input
            .require_model_match
            .unwrap_or(pool.require_model_match),
        excluded_worker_ids: Vec::new(),
        reroute_count: 0,
        id: uuid::Uuid::new_v4().to_string(),
        pool_id: pool.id.clone(),
        submitter_user_id: submitter.user_id.clone(),
        kind: "prompt".to_string(),
        target_url: None,
        api_key_id: submitter.api_key_id.clone(),
        api_key_name: submitter.api_key_name.clone(),
        prompt: input.prompt,
        model_label: input
            .model_label
            .filter(|label| !label.trim().is_empty())
            .or_else(|| pool.default_model_label.clone())
            .or_else(|| Some("chatgpt-6-pro".to_string())),
        project_url: input.project_url,
        tag: input.tag,
        pdf_base64: input.pdf_base64,
        pdf_name: input.pdf_name,
        attachment_base64: input.attachment_base64,
        attachment_name: input.attachment_name,
        conversation_id,
        is_followup,
        required_worker_label,
        client_ref: input.client_ref,
        status: OracleTaskStatus::Queued,
        phase: None,
        phase_detail: None,
        phase_at: None,
        assigned_worker_id: None,
        dispatched_at: None,
        lease_expires_at: None,
        retry_count: 0,
        max_retries: DEFAULT_ORACLE_TASK_MAX_RETRIES,
        attempt_count: 0,
        dispatch_attempt_id: None,
        response: None,
        response_chars: None,
        images: None,
        files: None,
        chatgpt_url: None,
        failure_reason: None,
        worker_script_version: None,
        completed_at: None,
        expires_at: None,
        created_at: now,
        updated_at: now,
    };

    db.collection::<OracleTask>(ORACLE_TASKS)
        .insert_one(&task)
        .session(&mut *mongo_session)
        .await?;

    let position = queue_position_in_session(db, mongo_session, &task).await?;
    Ok(SubmitOutcome {
        task,
        queue_position: position,
        deduplicated: false,
    })
}

pub(crate) fn validate_attach_url(chatgpt_url: &str) -> AppResult<()> {
    if chatgpt_url.is_empty() || chatgpt_url.len() > MAX_URL_LEN {
        return Err(AppError::ValidationError(
            "chatgpt_url must be 1-2048 chars".to_string(),
        ));
    }
    let trusted_origin = chatgpt_url.starts_with("https://chatgpt.com/")
        || chatgpt_url.starts_with("https://chat.openai.com/");
    if !trusted_origin || !chatgpt_url.contains("/c/") {
        return Err(AppError::ValidationError(
            "chatgpt_url must be a ChatGPT conversation URL".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_extract_url(url: &str) -> AppResult<()> {
    if url.is_empty() || url.len() > MAX_URL_LEN {
        return Err(AppError::ValidationError(
            "url must be 1-2048 chars".to_string(),
        ));
    }

    let parsed = url::Url::parse(url)
        .map_err(|_| AppError::ValidationError("url host is not allowed".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::ValidationError(
            "url host is not allowed".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::ValidationError(
            "url host is not allowed".to_string(),
        ));
    }

    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => {
            if is_blocked_ip(IpAddr::V4(ip)) {
                return Err(AppError::ValidationError(
                    "url host is not allowed".to_string(),
                ));
            }
        }
        Some(url::Host::Ipv6(ip)) => {
            if is_blocked_ip(IpAddr::V6(ip)) {
                return Err(AppError::ValidationError(
                    "url host is not allowed".to_string(),
                ));
            }
        }
        Some(url::Host::Domain(host)) => {
            if is_blocked_domain(host) {
                return Err(AppError::ValidationError(
                    "url host is not allowed".to_string(),
                ));
            }
        }
        None => {
            return Err(AppError::ValidationError(
                "url host is not allowed".to_string(),
            ));
        }
    }
    Ok(())
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => {
            if is_blocked_ipv6(v6) {
                return true;
            }
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_blocked_ipv4(v4);
            }
            false
        }
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || is_shared_cgnat_ipv4(ip)
}

fn is_shared_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (octets[0] & 0xfe) == 0xfc
        || (octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80)
}

fn is_blocked_domain(host: &str) -> bool {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "localhost"
            | "metadata.google.internal"
            | "metadata"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".intranet")
        || normalized.ends_with(".lan")
}

pub(super) async fn enforce_submit_quotas_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
) -> AppResult<()> {
    let queued = count_tasks_in_session(
        db,
        mongo_session,
        doc! { "pool_id": &pool.id, "status": "queued" },
    )
    .await?;
    if queued >= u64::from(pool.max_queue_length) {
        return Err(AppError::OracleQueueFull(format!(
            "pool '{}' already has {queued} queued tasks",
            pool.slug
        )));
    }
    let inflight = count_tasks_in_session(
        db,
        mongo_session,
        doc! {
            "pool_id": &pool.id,
            "submitter_user_id": &submitter.user_id,
            "status": { "$in": ["queued", "dispatched"] },
        },
    )
    .await?;
    if inflight >= u64::from(pool.per_user_max_inflight) {
        return Err(AppError::OracleQuotaExceeded(format!(
            "you already have {inflight} tasks in flight in pool '{}' (limit {})",
            pool.slug, pool.per_user_max_inflight
        )));
    }
    Ok(())
}

pub async fn extract_url(
    db: &mongodb::Database,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
    url: &str,
    model_label: Option<String>,
) -> AppResult<OracleTask> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_submitter = submitter.clone();
    let transaction_url = url.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_submitter,
                transaction_url,
                model_label,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_submitter,
                transaction_url,
                model_label,
            )| {
                Box::pin(async move {
                    let model_label = &*model_label;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let submitter = &*transaction_submitter;
                    let url = transaction_url.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        extract_url_in_session(
                            db,
                            mongo_session,
                            pool,
                            submitter,
                            url,
                            model_label.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn extract_url_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
    url: &str,
    model_label: Option<String>,
) -> AppResult<OracleTask> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    validate_extract_url(url)?;
    if !pool.allow_extract {
        return Err(AppError::OracleExtractDisabled(
            "extract is not enabled for this pool".to_string(),
        ));
    }
    if model_label
        .as_deref()
        .is_some_and(|m| m.len() > MAX_MODEL_LABEL_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "model exceeds {MAX_MODEL_LABEL_LEN} chars"
        )));
    }
    crate::services::oracle_mutation_service::lock_submitter(
        db,
        mongo_session,
        &submitter.user_id,
        pool,
    )
    .await?;

    enforce_submit_quotas_in_session(db, mongo_session, pool, submitter).await?;

    let now = Utc::now();
    let task = OracleTask {
        failure_detail: None,
        observed_model_switcher: None,
        observed_model_effort: None,
        require_model_match: true,
        excluded_worker_ids: Vec::new(),
        reroute_count: 0,
        id: uuid::Uuid::new_v4().to_string(),
        pool_id: pool.id.clone(),
        submitter_user_id: submitter.user_id.clone(),
        kind: "extract".to_string(),
        target_url: Some(url.to_string()),
        api_key_id: submitter.api_key_id.clone(),
        api_key_name: submitter.api_key_name.clone(),
        prompt: "[extract url]".to_string(),
        model_label: model_label.or_else(|| pool.default_model_label.clone()),
        project_url: None,
        tag: None,
        pdf_base64: None,
        pdf_name: None,
        attachment_base64: None,
        attachment_name: None,
        conversation_id: None,
        is_followup: false,
        required_worker_label: None,
        client_ref: None,
        status: OracleTaskStatus::Queued,
        phase: None,
        phase_detail: None,
        phase_at: None,
        assigned_worker_id: None,
        dispatched_at: None,
        lease_expires_at: None,
        retry_count: 0,
        max_retries: DEFAULT_ORACLE_TASK_MAX_RETRIES,
        attempt_count: 0,
        dispatch_attempt_id: None,
        response: None,
        response_chars: None,
        images: None,
        files: None,
        chatgpt_url: None,
        failure_reason: None,
        worker_script_version: None,
        completed_at: None,
        expires_at: None,
        created_at: now,
        updated_at: now,
    };
    db.collection::<OracleTask>(ORACLE_TASKS)
        .insert_one(&task)
        .session(&mut *mongo_session)
        .await?;

    Ok(task)
}

pub async fn attach_conversation(
    db: &mongodb::Database,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
    chatgpt_url: &str,
    tag: Option<String>,
) -> AppResult<(OracleSession, OracleTask)> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_submitter = submitter.clone();
    let transaction_chatgpt_url = chatgpt_url.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_submitter,
                transaction_chatgpt_url,
                tag,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_submitter,
                transaction_chatgpt_url,
                tag,
            )| {
                Box::pin(async move {
                    let tag = &*tag;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let submitter = &*transaction_submitter;
                    let chatgpt_url = transaction_chatgpt_url.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        attach_conversation_in_session(
                            db,
                            mongo_session,
                            pool,
                            submitter,
                            chatgpt_url,
                            tag.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn attach_conversation_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    submitter: &SubmitterIdentity,
    chatgpt_url: &str,
    tag: Option<String>,
) -> AppResult<(OracleSession, OracleTask)> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    validate_attach_url(chatgpt_url)?;
    if tag.as_deref().is_some_and(|t| t.len() > MAX_TAG_LEN) {
        return Err(AppError::ValidationError(format!(
            "tag exceeds {MAX_TAG_LEN} chars"
        )));
    }
    crate::services::oracle_mutation_service::lock_submitter(
        db,
        mongo_session,
        &submitter.user_id,
        pool,
    )
    .await?;

    enforce_submit_quotas_in_session(db, mongo_session, pool, submitter).await?;

    let now = Utc::now();
    let session = OracleSession {
        id: mint_conversation_id(),
        pool_id: pool.id.clone(),
        owner_user_id: submitter.user_id.clone(),
        origin: "imported".to_string(),
        api_key_id: submitter.api_key_id.clone(),
        tag: tag.clone(),
        chatgpt_url: Some(chatgpt_url.to_string()),
        owner_worker_label: None,
        turn_count: 0,
        last_task_id: None,
        closed_at: None,
        created_at: now,
        updated_at: now,
    };
    db.collection::<OracleSession>(ORACLE_SESSIONS)
        .insert_one(&session)
        .session(&mut *mongo_session)
        .await?;

    let task = OracleTask {
        failure_detail: None,
        observed_model_switcher: None,
        observed_model_effort: None,
        require_model_match: true,
        excluded_worker_ids: Vec::new(),
        reroute_count: 0,
        id: uuid::Uuid::new_v4().to_string(),
        pool_id: pool.id.clone(),
        submitter_user_id: submitter.user_id.clone(),
        kind: "scrape".to_string(),
        target_url: None,
        api_key_id: submitter.api_key_id.clone(),
        api_key_name: submitter.api_key_name.clone(),
        prompt: "[scrape transcript]".to_string(),
        model_label: pool.default_model_label.clone(),
        project_url: None,
        tag,
        pdf_base64: None,
        pdf_name: None,
        attachment_base64: None,
        attachment_name: None,
        conversation_id: Some(session.id.clone()),
        is_followup: false,
        required_worker_label: None,
        client_ref: None,
        status: OracleTaskStatus::Queued,
        phase: None,
        phase_detail: None,
        phase_at: None,
        assigned_worker_id: None,
        dispatched_at: None,
        lease_expires_at: None,
        retry_count: 0,
        max_retries: DEFAULT_ORACLE_TASK_MAX_RETRIES,
        attempt_count: 0,
        dispatch_attempt_id: None,
        response: None,
        response_chars: None,
        images: None,
        files: None,
        chatgpt_url: Some(chatgpt_url.to_string()),
        failure_reason: None,
        worker_script_version: None,
        completed_at: None,
        expires_at: None,
        created_at: now,
        updated_at: now,
    };
    db.collection::<OracleTask>(ORACLE_TASKS)
        .insert_one(&task)
        .session(&mut *mongo_session)
        .await?;

    Ok((session, task))
}

/// 1-based position among queued tasks of the same pool (0 = not queued).
pub(super) async fn queue_position_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    task: &OracleTask,
) -> AppResult<u64> {
    if task.status != OracleTaskStatus::Queued {
        return Ok(0);
    }
    let ahead = count_tasks_in_session(
        db,
        mongo_session,
        doc! {
            "pool_id": &task.pool_id,
            "status": "queued",
            "created_at": { "$lt": bson::DateTime::from_chrono(task.created_at) },
        },
    )
    .await?;
    Ok(ahead + 1)
}

/// Load a task for a consumer: the submitter always may read; the pool
/// owner / org admin may too.
pub async fn get_task_for_consumer(
    db: &mongodb::Database,
    actor_user_id: &str,
    task_id: &str,
) -> AppResult<(OracleTask, u64)> {
    let task = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one(doc! { "_id": task_id })
        .await?
        .ok_or_else(|| AppError::OracleTaskNotFound(task_id.to_string()))?;

    if task.submitter_user_id != actor_user_id {
        let pool = oracle_pool_service::get_pool_for_history(db, &task.pool_id).await?;
        oracle_pool_service::ensure_can_manage(db, actor_user_id, &pool)
            .await
            .map_err(|_| AppError::OracleTaskNotFound(task_id.to_string()))?;
    }

    let position = queue_position(db, &task).await?;
    Ok((task, position))
}

pub(crate) async fn get_task_for_consumer_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    actor_user_id: &str,
    task_id: &str,
) -> AppResult<(OracleTask, u64)> {
    let task = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one(doc! { "_id": task_id })
        .session(&mut *mongo_session)
        .await?
        .ok_or_else(|| AppError::OracleTaskNotFound(task_id.to_string()))?;

    if task.submitter_user_id != actor_user_id {
        let pool = crate::services::oracle_mutation_service::lookup_pool(
            db,
            mongo_session,
            &task.pool_id,
            true,
        )
        .await?;
        // Keep history reads lightweight; this helper authorizes a mutation.
        crate::services::oracle_mutation_service::lock_manager(
            db,
            mongo_session,
            actor_user_id,
            &pool.user_id,
        )
        .await
        .map_err(|error| match error {
            AppError::Forbidden(_) => AppError::OracleTaskNotFound(task_id.to_string()),
            other => other,
        })?;
    }

    let position = queue_position_in_session(db, mongo_session, &task).await?;
    Ok((task, position))
}

/// Cancel a queued or dispatched task. Dispatched workers learn about the
/// cancellation through their next heartbeat ack. Idempotent for tasks
/// already cancelled; other terminal states conflict.
pub async fn cancel_task(
    db: &mongodb::Database,
    actor_user_id: &str,
    task_id: &str,
    retention_days: u32,
) -> AppResult<OracleTask> {
    let transaction_db = db.clone();
    let transaction_actor_user_id = actor_user_id.to_owned();
    let transaction_task_id = task_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_actor_user_id,
                transaction_task_id,
                retention_days,
            ),
            |mongo_session, context| {
                let (
                    transaction_db,
                    transaction_actor_user_id,
                    transaction_task_id,
                    retention_days,
                ) = context;
                Box::pin(async move {
                    let retention_days = *retention_days;
                    let db = &*transaction_db;
                    let actor_user_id = transaction_actor_user_id.as_str();
                    let task_id = transaction_task_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        cancel_task_in_session(
                            db,
                            mongo_session,
                            actor_user_id,
                            task_id,
                            retention_days,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn cancel_task_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    actor_user_id: &str,
    task_id: &str,
    retention_days: u32,
) -> AppResult<OracleTask> {
    let (task, _) =
        get_task_for_consumer_in_session(db, mongo_session, actor_user_id, task_id).await?;
    crate::services::oracle_mutation_service::lock_pool(db, mongo_session, &task.pool_id).await?;
    match task.status {
        OracleTaskStatus::Cancelled => return Ok(task),
        OracleTaskStatus::Completed | OracleTaskStatus::Failed => {
            return Err(AppError::Conflict(format!(
                "task is already {}",
                task.status.as_str()
            )));
        }
        OracleTaskStatus::Queued | OracleTaskStatus::Dispatched => {}
    }

    let now = Utc::now();
    let updated = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one_and_update(
            doc! {
                "_id": task_id,
                "status": { "$in": ["queued", "dispatched"] },
            },
            doc! { "$set": {
                "status": "cancelled",
                "completed_at": bson::DateTime::from_chrono(now),
                "expires_at": bson::DateTime::from_chrono(terminal_expiry(retention_days)),
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?;

    updated.ok_or_else(|| AppError::Conflict("task reached a terminal state first".to_string()))
}

fn terminal_expiry(retention_days: u32) -> chrono::DateTime<Utc> {
    Utc::now() + Duration::days(i64::from(retention_days))
}

pub(crate) fn validate_worker_label(label: &str) -> AppResult<()> {
    let ok = !label.is_empty()
        && label.len() <= MAX_WORKER_LABEL_LEN
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err(AppError::ValidationError(format!(
            "worker label must be 1-{MAX_WORKER_LABEL_LEN} chars of letters, digits, '-', '_'"
        )));
    }
    Ok(())
}

fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        value.chars().take(max).collect()
    }
}

struct WorkerPresenceInput<'a> {
    current_task_id: Option<&'a str>,
    script_version: Option<&'a str>,
    _page_url: Option<&'a str>,
    authorized_worker: Option<&'a OracleWorker>,
}

async fn upsert_worker_presence_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    input: WorkerPresenceInput<'_>,
) -> AppResult<()> {
    let WorkerPresenceInput {
        current_task_id,
        script_version,
        authorized_worker,
        ..
    } = input;
    let now = bson::DateTime::from_chrono(Utc::now());
    let mut set = doc! {
        "pool_id": &pool.id,
        "worker_label": worker_label,
        "last_seen_at": now,
    };
    match current_task_id {
        Some(task_id) => set.insert("current_task_id", task_id),
        None => set.insert("current_task_id", bson::Bson::Null),
    };
    if let Some(v) = script_version {
        set.insert("script_version", truncate_chars(v, 64));
    }
    let filter = authorized_worker
        .map(super::oracle_worker_enrollment_service::worker_filter)
        .unwrap_or_else(|| doc! { "_id": worker_doc_id(&pool.id, worker_label) });
    let updated = db.collection::<Document>(ORACLE_WORKERS)
        .update_one(
            filter,
            doc! {
                "$set": set,
                "$unset": { "page_url": "" },
                "$setOnInsert": { "first_seen_at": now, "desired_state": "active", "generation": uuid::Uuid::new_v4().to_string() },
            },
        )
        .upsert(authorized_worker.is_none())
        .session(&mut *mongo_session).await?;
    if authorized_worker.is_some() && updated.matched_count == 0 {
        return Err(AppError::OracleWorkerTokenInvalid);
    }
    Ok(())
}

/// Requeue expired dispatches at the FIFO front while retry budget remains,
/// then fail exhausted tasks with a retention TTL.
pub(super) async fn requeue_expired_leases_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    retention_days: u32,
) -> AppResult<u64> {
    let now_chrono = Utc::now();
    let now = bson::DateTime::from_chrono(now_chrono);
    let retryable = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .update_many(
            doc! {
                "pool_id": pool_id,
                "status": "dispatched",
                "lease_expires_at": { "$lt": now },
                "$expr": {
                    "$lt": [
                        { "$ifNull": ["$retry_count", 0] },
                        { "$ifNull": ["$max_retries", DEFAULT_ORACLE_TASK_MAX_RETRIES as i64] },
                    ]
                },
            },
            doc! {
                "$set": {
                    "status": "queued",
                    "phase": "requeued_after_lease_expiry",
                    "updated_at": now,
                },
                "$inc": { "retry_count": 1_i64 },
                "$unset": {
                    "assigned_worker_id": "",
                    "dispatched_at": "",
                    "lease_expires_at": "",
                    "dispatch_attempt_id": "",
                },
            },
        )
        .session(&mut *mongo_session)
        .await?;

    let exhausted = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .update_many(
            doc! {
                "pool_id": pool_id,
                "status": "dispatched",
                "lease_expires_at": { "$lt": now },
                "$expr": {
                    "$gte": [
                        { "$ifNull": ["$retry_count", 0] },
                        { "$ifNull": ["$max_retries", DEFAULT_ORACLE_TASK_MAX_RETRIES as i64] },
                    ]
                },
            },
            doc! {
                "$set": {
                    "status": "failed",
                    "phase": "infrastructure_retry_exhausted",
                    "failure_reason": "infrastructure_retry_exhausted",
                    "completed_at": now,
                    "expires_at": bson::DateTime::from_chrono(
                        now_chrono + Duration::days(i64::from(retention_days))
                    ),
                    "updated_at": now,
                },
                "$unset": {
                    "assigned_worker_id": "",
                    "dispatched_at": "",
                    "lease_expires_at": "",
                    "dispatch_attempt_id": "",
                },
            },
        )
        .session(&mut *mongo_session)
        .await?;

    Ok(retryable.modified_count + exhausted.modified_count)
}

/// Affinity escape hatch — the "lease/age fallback" the issue deferred.
///
/// A follow-up pinned (`required_worker_label`) to an owning account whose
/// worker never comes back would otherwise sit queued forever: it is never
/// dispatched to a non-matching worker, so its lease never starts and
/// `requeue_expired_leases` never touches it, yet it keeps counting against
/// the submitter's inflight quota and the pool queue cap (see
/// `enforce_submit_quotas`). Once such a task has waited a full
/// `task_timeout_secs` window — generous enough to absorb a tab reload or
/// network blip — without its owner claiming it, drop the pin so any worker
/// may claim it. A non-owner that picks it up cannot reopen the other
/// account's `/c/<id>` and will report an extraction failure, but that
/// surfaces a terminal error and frees the quota instead of leaking it.
pub(super) async fn release_stale_affinity_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
) -> AppResult<u64> {
    let now = Utc::now();
    let cutoff = now - Duration::seconds(pool.task_timeout_secs as i64);
    let tasks = db.collection::<Document>(ORACLE_TASKS);
    let rows: Vec<Document> = tasks
        .find(doc! {
            "pool_id": &pool.id, "status":"queued", "required_worker_label":{"$ne":null},
            "created_at":{"$lt":bson::DateTime::from_chrono(cutoff)},
        })
        .projection(doc! {"_id":1})
        .sort(doc! {"created_at":1,"_id":1})
        .limit(TASK_MAINTENANCE_BATCH_SIZE)
        .session(&mut *mongo_session)
        .await?
        .stream(&mut *mongo_session)
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let ids: Vec<_> = rows
        .iter()
        .map(|row| {
            row.get("_id")
                .cloned()
                .ok_or_else(|| AppError::Internal("invalid Oracle task ID".into()))
        })
        .collect::<AppResult<_>>()?;
    let result = tasks.update_many(doc! {"_id":{"$in":ids}}, doc! {
        "$set":{"phase":"affinity_released_after_grace","updated_at":bson::DateTime::from_chrono(now)},
        "$unset":{"required_worker_label":""},
    }).session(&mut *mongo_session).await?;
    Ok(result.modified_count)
}

/// The payload a worker receives for a claimed task. Field names mirror
/// the local oracle servers' task dicts so the userscript port stays a
/// thin diff.
#[derive(serde::Serialize)]
pub struct WorkerTaskPayload {
    pub task_id: String,
    pub attempts: u32,
    pub require_model_match: bool,
    pub reroute_count: u32,
    pub retry_count: u32,
    pub max_retries: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch_attempt_id: Option<String>,
    pub kind: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_url: Option<String>,
    pub is_followup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_project_url: Option<String>,
    pub assigned_worker: String,
    pub submitted_at: String,
}

pub(super) async fn worker_payload_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    task: &OracleTask,
    worker_label: &str,
) -> AppResult<WorkerTaskPayload> {
    // Follow-ups navigate back to the pinned conversation URL.
    let conversation_url = if task.reroute_count > 0 && !task.is_followup {
        task.chatgpt_url.clone()
    } else {
        match &task.conversation_id {
            Some(conv_id) => db
                .collection::<OracleSession>(ORACLE_SESSIONS)
                .find_one(doc! { "_id": conv_id })
                .session(&mut *mongo_session)
                .await?
                .and_then(|s| s.chatgpt_url),
            None => task.chatgpt_url.clone(),
        }
    };
    Ok(WorkerTaskPayload {
        task_id: task.id.clone(),
        attempts: task.attempt_count,
        require_model_match: task.require_model_match,
        reroute_count: task.reroute_count,
        retry_count: task.retry_count,
        max_retries: task.max_retries,
        dispatch_attempt_id: task.dispatch_attempt_id.clone(),
        kind: task.kind.clone(),
        prompt: task.prompt.clone(),
        target_url: task.target_url.clone(),
        conversation_id: task.conversation_id.clone(),
        conversation_url,
        is_followup: task.is_followup,
        model: task.model_label.clone(),
        tag: task.tag.clone(),
        pdf_base64: task.pdf_base64.clone(),
        pdf_name: task.pdf_name.clone(),
        attachment_base64: task.attachment_base64.clone(),
        attachment_name: task.attachment_name.clone(),
        required_project_url: task
            .project_url
            .clone()
            .or_else(|| pool.chatgpt_project_url.clone()),
        assigned_worker: worker_label.to_string(),
        submitted_at: task.created_at.to_rfc3339(),
    })
}

#[cfg(test)]
pub async fn claim_task(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    script_version: Option<&str>,
    page_url: Option<&str>,
) -> AppResult<Option<WorkerTaskPayload>> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_script_version = script_version.map(str::to_owned);
    let transaction_page_url = page_url.map(str::to_owned);
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_script_version,
                transaction_page_url,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_script_version,
                transaction_page_url,
            )| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let script_version = transaction_script_version.as_deref();
                    let page_url = transaction_page_url.as_deref();
                    crate::services::api_key_mutation_service::transaction_result(
                        claim_task_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            script_version,
                            page_url,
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
pub(crate) async fn claim_task_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    script_version: Option<&str>,
    page_url: Option<&str>,
) -> AppResult<Option<WorkerTaskPayload>> {
    claim_task_with_retention_in_session(
        db,
        mongo_session,
        pool,
        worker_label,
        WorkerClaimInput {
            script_version,
            page_url,
            authorized_worker: None,
        },
        30,
    )
    .await
}

/// Requeues expired leases, releases stale affinity, idempotently returns the
/// worker's live dispatch, or atomically claims the oldest eligible task.
/// `None` means the worker is idle.
pub async fn claim_task_with_retention(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    script_version: Option<&str>,
    page_url: Option<&str>,
    retention_days: u32,
    authorized_worker: Option<&OracleWorker>,
) -> AppResult<Option<WorkerTaskPayload>> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_script_version = script_version.map(str::to_owned);
    let transaction_page_url = page_url.map(str::to_owned);
    let transaction_authorized_worker = authorized_worker.cloned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_script_version,
                transaction_page_url,
                retention_days,
                transaction_authorized_worker,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_script_version,
                transaction_page_url,
                retention_days,
                transaction_authorized_worker,
            )| {
                Box::pin(async move {
                    let retention_days = *retention_days;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let script_version = transaction_script_version.as_deref();
                    let page_url = transaction_page_url.as_deref();
                    let authorized_worker = transaction_authorized_worker.as_ref();
                    crate::services::api_key_mutation_service::transaction_result(
                        claim_task_with_retention_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            WorkerClaimInput {
                                script_version,
                                page_url,
                                authorized_worker,
                            },
                            retention_days,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

struct WorkerClaimInput<'a> {
    pub script_version: Option<&'a str>,
    pub page_url: Option<&'a str>,
    pub authorized_worker: Option<&'a OracleWorker>,
}

async fn claim_task_with_retention_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    input: WorkerClaimInput<'_>,
    retention_days: u32,
) -> AppResult<Option<WorkerTaskPayload>> {
    let WorkerClaimInput {
        script_version,
        page_url,
        authorized_worker,
    } = input;
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    validate_worker_label(worker_label)?;
    if let Some(worker) = authorized_worker {
        super::oracle_worker_enrollment_service::ensure_current_worker_in_session(
            db,
            mongo_session,
            worker,
        )
        .await?;
    }
    requeue_expired_leases_in_session(db, mongo_session, &pool.id, retention_days).await?;
    release_stale_affinity_in_session(db, mongo_session, pool).await?;

    let now = Utc::now();
    let lease = now + Duration::seconds(pool.task_timeout_secs as i64);

    // Idempotent resume of this worker's pending task.
    let resumed = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one_and_update(
            doc! {
                "pool_id": &pool.id,
                "status": "dispatched",
                "assigned_worker_id": worker_label,
            },
            doc! { "$set": {
                "lease_expires_at": bson::DateTime::from_chrono(lease),
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?;
    if let Some(task) = resumed {
        upsert_worker_presence_in_session(
            db,
            mongo_session,
            pool,
            worker_label,
            WorkerPresenceInput {
                current_task_id: Some(&task.id),
                script_version,
                _page_url: page_url,
                authorized_worker,
            },
        )
        .await?;
        return Ok(Some(
            worker_payload_in_session(db, mongo_session, pool, &task, worker_label).await?,
        ));
    }

    upsert_worker_presence_in_session(
        db,
        mongo_session,
        pool,
        worker_label,
        WorkerPresenceInput {
            current_task_id: None,
            script_version,
            _page_url: page_url,
            authorized_worker,
        },
    )
    .await?;
    settle_unroutable_capacity_tasks_in_session(db, mongo_session, &pool.id, retention_days)
        .await?;
    if !super::oracle_worker_service::accepts_new_tasks_in_session(
        db,
        mongo_session,
        &pool.id,
        worker_label,
    )
    .await?
    {
        return Ok(None);
    }

    // The pool fence serializes this capacity check with concurrent claims.
    let dispatched = count_tasks_in_session(
        db,
        mongo_session,
        doc! { "pool_id": &pool.id, "status": "dispatched" },
    )
    .await?;
    if dispatched >= u64::from(pool.max_workers) {
        return Ok(None);
    }

    // Fresh tasks (`required_worker_label` absent/null — `{ $eq: null }`
    // matches both) are claimable by any worker; a follow-up pinned to a
    // specific account is claimable only by that account's worker, so
    // multi-turn lands back on the account that owns the conversation.
    let dispatch_attempt_id = uuid::Uuid::new_v4().to_string();
    let claimed = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one_and_update(
            doc! {
                "pool_id": &pool.id,
                "status": "queued",
                "excluded_worker_ids": { "$ne": worker_label },
                "$or": [
                    { "required_worker_label": null },
                    { "required_worker_label": worker_label },
                ],
            },
            doc! {
                "$set": {
                    "status": "dispatched",
                    "failure_reason": bson::Bson::Null,
                    "assigned_worker_id": worker_label,
                    "dispatch_attempt_id": &dispatch_attempt_id,
                    "dispatched_at": bson::DateTime::from_chrono(now),
                    "lease_expires_at": bson::DateTime::from_chrono(lease),
                    "phase": "dispatched",
                    "phase_at": bson::DateTime::from_chrono(now),
                    "updated_at": bson::DateTime::from_chrono(now),
                },
                "$inc": { "attempt_count": 1_i64 },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .sort(doc! { "created_at": 1 })
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?;

    match claimed {
        Some(task) => {
            upsert_worker_presence_in_session(
                db,
                mongo_session,
                pool,
                worker_label,
                WorkerPresenceInput {
                    current_task_id: Some(&task.id),
                    script_version,
                    _page_url: page_url,
                    authorized_worker,
                },
            )
            .await?;
            Ok(Some(
                worker_payload_in_session(db, mongo_session, pool, &task, worker_label).await?,
            ))
        }
        None => Ok(None),
    }
}

/// Outcome of a worker ack/heartbeat: `Cancelled` tells the tab to abandon
/// the task (the cancellation back-channel of the local oracle protocol).
#[derive(Debug, PartialEq)]
pub enum AckOutcome {
    Ok,
    Cancelled,
}

#[cfg(test)]
pub async fn worker_ack(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerAckInput<'_>,
) -> AppResult<AckOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            )| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        worker_ack_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            input.clone(),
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
pub(crate) async fn worker_ack_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerAckInput<'_>,
) -> AppResult<AckOutcome> {
    worker_ack_fenced_in_session(db, mongo_session, pool, worker_label, task_id, input).await
}

#[derive(Clone)]
pub struct WorkerAckInput<'a> {
    pub authorized_worker: Option<&'a OracleWorker>,
    pub phase: Option<&'a str>,
    pub phase_detail: Option<&'a str>,
    pub script_version: Option<&'a str>,
    pub page_url: Option<&'a str>,
    pub dispatch_attempt_id: Option<&'a str>,
}

/// Refreshes the lease and records progress. Returns `Cancelled` when the
/// optional attempt fence or worker assignment is no longer live.
pub async fn worker_ack_fenced(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerAckInput<'_>,
) -> AppResult<AckOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            )| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        worker_ack_fenced_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            input.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn worker_ack_fenced_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerAckInput<'_>,
) -> AppResult<AckOutcome> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    validate_worker_label(worker_label)?;
    if let Some(worker) = input.authorized_worker {
        super::oracle_worker_enrollment_service::ensure_current_worker_in_session(
            db,
            mongo_session,
            worker,
        )
        .await?;
    }
    let now = Utc::now();
    let lease = now + Duration::seconds(pool.task_timeout_secs as i64);

    let mut set = doc! {
        "lease_expires_at": bson::DateTime::from_chrono(lease),
        "updated_at": bson::DateTime::from_chrono(now),
    };
    if let Some(phase) = input.phase {
        set.insert("phase", truncate_chars(phase, MAX_PHASE_LEN));
        set.insert("phase_at", bson::DateTime::from_chrono(now));
    }
    if let Some(detail) = input.phase_detail {
        set.insert("phase_detail", truncate_chars(detail, MAX_PHASE_DETAIL_LEN));
    }

    let mut filter = doc! {
        "_id": task_id,
        "pool_id": &pool.id,
        "status": "dispatched",
        "assigned_worker_id": worker_label,
    };
    if let Some(attempt_id) = input.dispatch_attempt_id {
        filter.insert("dispatch_attempt_id", attempt_id);
    }

    let updated = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .update_one(filter, doc! { "$set": set })
        .session(&mut *mongo_session)
        .await?;

    upsert_worker_presence_in_session(
        db,
        mongo_session,
        pool,
        worker_label,
        WorkerPresenceInput {
            current_task_id: (updated.matched_count > 0).then_some(task_id),
            script_version: input.script_version,
            _page_url: input.page_url,
            authorized_worker: input.authorized_worker,
        },
    )
    .await?;

    if updated.matched_count == 0 {
        return Ok(AckOutcome::Cancelled);
    }
    Ok(AckOutcome::Ok)
}

#[derive(Debug, PartialEq)]
pub enum ResultOutcome {
    Completed,
    Failed,
    Requeued,
    /// The task was no longer this worker's live dispatch; result dropped.
    Ignored,
}

/// Worker-reported image payload (base64 over the wire), validated and decoded
/// to bytes before storage. The handler maps its request DTO to this type.
#[derive(Clone)]
pub struct ResultImage {
    pub mime: String,
    pub data_base64: String,
    pub name: Option<String>,
}

/// Worker-reported generic file payload (base64 over the wire), validated and
/// decoded before storage. Names are mandatory and sanitized server-side.
#[derive(Clone)]
pub struct ResultFile {
    pub name: String,
    pub mime: String,
    pub data_base64: String,
}

/// Validate + decode worker images: drop non-`image/*` and undecodable entries,
/// enforce the count cap and the per-image / aggregate decoded-byte caps.
/// Best-effort — one malformed image is skipped, never fatal, so a bad entry
/// can't fail an otherwise-good turn.
fn decode_result_images(images: Vec<ResultImage>, artifact_total: &mut usize) -> Vec<OracleImage> {
    use base64::Engine;
    let mut out: Vec<OracleImage> = Vec::new();
    let mut image_total = 0usize;
    for img in images.into_iter().take(MAX_RESULT_IMAGES) {
        let mime = img.mime.trim();
        if !mime.starts_with("image/") || mime.len() > MAX_IMAGE_MIME_LEN {
            continue;
        }
        let Ok(bytes) =
            base64::engine::general_purpose::STANDARD.decode(img.data_base64.as_bytes())
        else {
            continue;
        };
        if bytes.is_empty() || bytes.len() > MAX_RESULT_IMAGE_BYTES {
            continue;
        }
        if image_total + bytes.len() > MAX_RESULT_IMAGES_TOTAL_BYTES
            || *artifact_total + bytes.len() > MAX_RESULT_ARTIFACTS_TOTAL_BYTES
        {
            break;
        }
        image_total += bytes.len();
        *artifact_total += bytes.len();
        let name = img
            .name
            .map(|n| truncate_chars(&n, MAX_IMAGE_NAME_LEN))
            .filter(|n| !n.is_empty());
        out.push(OracleImage {
            mime: mime.to_string(),
            data: bytes,
            name,
        });
    }
    out
}

fn sanitize_result_file_name(name: &str, fallback_index: usize) -> String {
    let mut safe: String = name
        .trim()
        .chars()
        .take(MAX_FILE_NAME_LEN)
        .map(|character| {
            if character == '/'
                || character == '\\'
                || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
                || character.is_control()
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    safe = safe
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .trim()
        .to_string();
    if safe.is_empty() {
        format!("file_{fallback_index}")
    } else {
        safe
    }
}

/// Validate + decode generic result files. MIME values are opaque but bounded
/// and free of control characters; malformed entries are skipped independently.
fn decode_result_files(files: Vec<ResultFile>, artifact_total: &mut usize) -> Vec<OracleFile> {
    use base64::Engine;
    let mut out = Vec::new();
    let mut file_total = 0usize;
    for (index, file) in files.into_iter().take(MAX_RESULT_FILES).enumerate() {
        let mime = file.mime.trim();
        if mime.is_empty() || mime.len() > MAX_FILE_MIME_LEN || mime.chars().any(char::is_control) {
            continue;
        }
        let Ok(bytes) =
            base64::engine::general_purpose::STANDARD.decode(file.data_base64.as_bytes())
        else {
            continue;
        };
        if bytes.is_empty() || bytes.len() > MAX_RESULT_FILE_BYTES {
            continue;
        }
        if file_total + bytes.len() > MAX_RESULT_FILES_TOTAL_BYTES
            || *artifact_total + bytes.len() > MAX_RESULT_ARTIFACTS_TOTAL_BYTES
        {
            break;
        }
        file_total += bytes.len();
        *artifact_total += bytes.len();
        out.push(OracleFile {
            name: sanitize_result_file_name(&file.name, index + 1),
            mime: mime.to_string(),
            data: bytes,
        });
    }
    out
}

#[cfg(test)]
pub async fn worker_submit_result(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerResultInput<'_>,
) -> AppResult<ResultOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            )| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        worker_submit_result_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            input.clone(),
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
pub(crate) async fn worker_submit_result_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerResultInput<'_>,
) -> AppResult<ResultOutcome> {
    worker_submit_result_fenced_in_session(db, mongo_session, pool, worker_label, task_id, input)
        .await
}

#[derive(Clone)]
pub struct WorkerResultInput<'a> {
    pub failure_detail: Option<&'a str>,
    pub observed_model_switcher: Option<&'a str>,
    pub observed_model_effort: Option<&'a str>,
    pub authorized_worker: Option<&'a OracleWorker>,
    pub response: &'a str,
    pub images: Vec<ResultImage>,
    pub files: Vec<ResultFile>,
    pub chatgpt_url: Option<&'a str>,
    pub model: Option<&'a str>,
    pub script_version: Option<&'a str>,
    pub retention_days: u32,
    pub dispatch_attempt_id: Option<&'a str>,
}

fn worker_error_code(response: &str) -> Option<&str> {
    let code = response.strip_prefix("ERROR:")?.trim();
    (!code.is_empty()
        && code.len() <= MAX_PHASE_LEN
        && code.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        }))
    .then_some(code)
}

/// Bounded metadata only: never accept error messages or URLs.
pub(crate) fn valid_failure_detail(value: &str) -> bool {
    let mut parts = value.split('@');
    let valid = |s: &str, max| {
        !s.is_empty()
            && s.len() <= max
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    valid(parts.next().unwrap_or_default(), 64)
        && parts.next().is_none_or(|phase| valid(phase, 40))
        && parts.next().is_none()
}

fn valid_switcher_metadata(value: &str) -> bool {
    static SHAPE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(gpt_[0-9]{1,3}(_[0-9]{1,3})?(_pro)?|unrecognized|absent)$").unwrap()
    });
    SHAPE.is_match(value)
}

fn validate_result_metadata(input: &WorkerResultInput<'_>) -> AppResult<()> {
    if input
        .failure_detail
        .is_some_and(|v| !valid_failure_detail(v))
    {
        return Err(AppError::ValidationError(
            "invalid failure_detail".to_string(),
        ));
    }
    if input
        .observed_model_switcher
        .is_some_and(|v| !valid_switcher_metadata(v))
        || input.observed_model_effort.is_some_and(|v| {
            !matches!(
                v,
                "pro"
                    | "pro_extended"
                    | "pro_standard"
                    | "extra_high"
                    | "high"
                    | "medium"
                    | "instant"
                    | "unrecognized"
                    | "absent"
            )
        })
    {
        return Err(AppError::ValidationError(
            "invalid observed model metadata".to_string(),
        ));
    }
    Ok(())
}

pub(super) async fn record_failure_detail_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    input: &WorkerResultInput<'_>,
) -> AppResult<()> {
    if let Some(detail) = input.failure_detail {
        let filter = input
            .authorized_worker
            .map(super::oracle_worker_enrollment_service::worker_filter)
            .unwrap_or_else(|| doc! { "_id": worker_doc_id(&pool.id, worker_label) });
        db.collection::<Document>(ORACLE_WORKERS)
            .update_one(filter, doc! { "$set": { "last_error": detail } })
            .session(&mut *mongo_session)
            .await?;
    }
    Ok(())
}

pub(super) async fn has_capacity_alternative_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    excluded: &[String],
) -> AppResult<bool> {
    let now = Utc::now();
    Ok(db.collection::<Document>(ORACLE_WORKERS).find_one(doc! {
        "pool_id": pool_id, "worker_label": { "$nin": excluded },
        "last_seen_at": { "$gte": bson::DateTime::from_chrono(now - Duration::seconds(WORKER_RECENT_SECS)) },
        "desired_state": { "$ne": "draining" }, "logged_in": { "$ne": false }, "chrome_alive": { "$ne": false },
        "$or": [{ "cooldown_until": null }, { "cooldown_until": { "$lte": bson::DateTime::from_chrono(now) } }],
    }).session(&mut *mongo_session).await?.is_some())
}

// A worker may disappear after a reroute was queued. Recheck at the same lazy
// claim/status boundaries as lease expiry so that capacity failures never park.

pub(super) async fn settle_unroutable_capacity_tasks_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool_id: &str,
    retention_days: u32,
) -> AppResult<()> {
    #[derive(serde::Deserialize)]
    struct CapacityTask {
        #[serde(rename = "_id")]
        id: String,
        #[serde(default)]
        excluded_worker_ids: Vec<String>,
        failure_reason: Option<String>,
        reroute_count: u32,
    }
    let tasks = db.collection::<CapacityTask>(ORACLE_TASKS);
    let mut cursor = tasks.find(doc! { "pool_id": pool_id, "status": "queued", "reroute_count": { "$gt": 0 }, "failure_reason": { "$in": WORKER_CAPACITY_FAILURES } })
        .projection(doc! {"_id":1,"excluded_worker_ids":1,"failure_reason":1,"reroute_count":1})
        .sort(doc! {"created_at":1,"_id":1}).session(&mut *mongo_session).await?;
    let mut failed = 0;
    while let Some(task) = cursor.next(&mut *mongo_session).await.transpose()? {
        if has_capacity_alternative_in_session(
            db,
            mongo_session,
            pool_id,
            &task.excluded_worker_ids,
        )
        .await?
        {
            continue;
        }
        let code = task
            .failure_reason
            .as_deref()
            .unwrap_or("model_unavailable");
        let result = tasks.update_one(doc! { "_id": &task.id, "status": "queued", "reroute_count": task.reroute_count }, doc! { "$set": {
            "status": "failed", "response": format!("ERROR: {code}"), "phase": code,
            "completed_at": bson::DateTime::from_chrono(Utc::now()), "expires_at": bson::DateTime::from_chrono(terminal_expiry(retention_days)),
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        } }).session(&mut *mongo_session).await?;
        failed += result.modified_count;
        if failed >= TASK_MAINTENANCE_BATCH_SIZE as u64 {
            break;
        }
    }
    Ok(())
}

/// Stores a fenced worker result. Empty or `ERROR:` text fails unless valid
/// images or files make the turn a successful artifact-only response.
pub async fn worker_submit_result_fenced(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerResultInput<'_>,
) -> AppResult<ResultOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            )| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        worker_submit_result_fenced_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            input.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn worker_submit_result_fenced_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    mut input: WorkerResultInput<'_>,
) -> AppResult<ResultOutcome> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    validate_worker_label(worker_label)?;
    if let Some(worker) = input.authorized_worker {
        super::oracle_worker_enrollment_service::ensure_current_worker_in_session(
            db,
            mongo_session,
            worker,
        )
        .await?;
    }
    validate_result_metadata(&input)?;
    let now = Utc::now();
    let trimmed = input.response.trim();
    let mut artifact_total = 0usize;
    let stored_images =
        decode_result_images(std::mem::take(&mut input.images), &mut artifact_total);
    let stored_files = decode_result_files(std::mem::take(&mut input.files), &mut artifact_total);
    let has_images = !stored_images.is_empty();
    let has_files = !stored_files.is_empty();
    let is_failure =
        (trimmed.is_empty() && !has_images && !has_files) || trimmed.starts_with("ERROR:");
    let worker_error = worker_error_code(trimmed);
    let stored_response = truncate_chars(input.response, MAX_RESPONSE_CHARS);
    let response_chars = stored_response.chars().count() as u64;

    let mut live_dispatch = doc! {
        "_id": task_id,
        "pool_id": &pool.id,
        "status": "dispatched",
        "assigned_worker_id": worker_label,
    };
    if let Some(attempt_id) = input.dispatch_attempt_id {
        live_dispatch.insert("dispatch_attempt_id", attempt_id);
    }

    if worker_error.is_some_and(|code| WORKER_CAPACITY_FAILURES.contains(&code)) {
        let tasks = db.collection::<OracleTask>(ORACLE_TASKS);
        let Some(task) = tasks
            .find_one(live_dispatch.clone())
            .session(&mut *mongo_session)
            .await?
        else {
            return Ok(ResultOutcome::Ignored);
        };
        let mut excluded = task.excluded_worker_ids.clone();
        if !excluded.iter().any(|label| label == worker_label) {
            excluded.push(worker_label.to_string());
        }
        // Account-pinned conversations cannot cross accounts. Preserve affinity.
        let eligible = task.required_worker_label.is_none()
            && task.reroute_count < MAX_CAPACITY_REROUTES
            && has_capacity_alternative_in_session(db, mongo_session, &pool.id, &excluded).await?;
        if eligible {
            // CAS uses the same lease/attempt fences as every result path.
            let result = tasks.update_one(live_dispatch.clone(), doc! {
                "$set": { "status": "queued", "phase": "requeued_after_capacity_failure", "failure_detail": input.failure_detail,
                        "observed_model_switcher": input.observed_model_switcher,
                        "observed_model_effort": input.observed_model_effort, "failure_reason": worker_error,
                    "excluded_worker_ids": &excluded, "updated_at": bson::DateTime::from_chrono(now) },
                "$inc": { "reroute_count": 1_i64 },
                "$unset": { "assigned_worker_id": "", "dispatched_at": "", "lease_expires_at": "", "dispatch_attempt_id": "", "chatgpt_url": "" },
            }).session(&mut *mongo_session).await?;
            if result.modified_count == 0 {
                return Ok(ResultOutcome::Ignored);
            }
            upsert_worker_presence_in_session(
                db,
                mongo_session,
                pool,
                worker_label,
                WorkerPresenceInput {
                    current_task_id: None,
                    script_version: input.script_version,
                    _page_url: None,
                    authorized_worker: input.authorized_worker,
                },
            )
            .await?;
            record_failure_detail_in_session(db, mongo_session, pool, worker_label, &input).await?;
            return Ok(ResultOutcome::Requeued);
        }
        // No alternate recent capacity, or bound reached: settle below with the original code.
    }

    if worker_error.is_some_and(|code| WORKER_INFRASTRUCTURE_FAILURES.contains(&code)) {
        let tasks = db.collection::<OracleTask>(ORACLE_TASKS);
        let mut retryable_filter = live_dispatch.clone();
        retryable_filter.insert(
            "$expr",
            doc! {
                "$lt": [
                    { "$ifNull": ["$retry_count", 0] },
                    { "$ifNull": ["$max_retries", DEFAULT_ORACLE_TASK_MAX_RETRIES as i64] },
                ]
            },
        );
        let requeued = tasks
            .find_one_and_update(
                retryable_filter,
                doc! {
                    "$set": {
                        "status": "queued",
                        "phase": "requeued_after_browser_failure",
                        "failure_detail": input.failure_detail,
                        "observed_model_switcher": input.observed_model_switcher,
                        "observed_model_effort": input.observed_model_effort,
                        "updated_at": bson::DateTime::from_chrono(now),
                    },
                    "$inc": { "retry_count": 1_i64 },
                    "$unset": {
                        "assigned_worker_id": "",
                        "dispatched_at": "",
                        "lease_expires_at": "",
                        "dispatch_attempt_id": "",
                    },
                },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .return_document(ReturnDocument::After)
                    .build(),
            )
            .session(&mut *mongo_session)
            .await?;
        if requeued.is_some() {
            upsert_worker_presence_in_session(
                db,
                mongo_session,
                pool,
                worker_label,
                WorkerPresenceInput {
                    current_task_id: None,
                    script_version: input.script_version,
                    _page_url: None,
                    authorized_worker: input.authorized_worker,
                },
            )
            .await?;
            record_failure_detail_in_session(db, mongo_session, pool, worker_label, &input).await?;
            return Ok(ResultOutcome::Requeued);
        }

        let mut exhausted_filter = live_dispatch;
        exhausted_filter.insert(
            "$expr",
            doc! {
                "$gte": [
                    { "$ifNull": ["$retry_count", 0] },
                    { "$ifNull": ["$max_retries", DEFAULT_ORACLE_TASK_MAX_RETRIES as i64] },
                ]
            },
        );
        let exhausted_response = "ERROR: infrastructure_retry_exhausted";
        let exhausted = tasks
            .find_one_and_update(
                exhausted_filter,
                doc! {
                    "$set": {
                        "status": "failed",
                        "phase": "infrastructure_retry_exhausted",
                        "failure_reason": "infrastructure_retry_exhausted",
                        "response": exhausted_response,
                        "failure_detail": input.failure_detail,
                        "observed_model_switcher": input.observed_model_switcher,
                        "observed_model_effort": input.observed_model_effort,
                        "response_chars": exhausted_response.len() as i64,
                        "completed_at": bson::DateTime::from_chrono(now),
                        "expires_at": bson::DateTime::from_chrono(terminal_expiry(input.retention_days)),
                        "updated_at": bson::DateTime::from_chrono(now),
                    },
                    "$unset": {
                        "assigned_worker_id": "",
                        "dispatched_at": "",
                        "lease_expires_at": "",
                        "dispatch_attempt_id": "",
                    },
                },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .return_document(ReturnDocument::After)
                    .build(),
            )
            .session(&mut *mongo_session).await?;
        upsert_worker_presence_in_session(
            db,
            mongo_session,
            pool,
            worker_label,
            WorkerPresenceInput {
                current_task_id: None,
                script_version: input.script_version,
                _page_url: None,
                authorized_worker: input.authorized_worker,
            },
        )
        .await?;
        if exhausted.is_some() {
            record_failure_detail_in_session(db, mongo_session, pool, worker_label, &input).await?;
        }
        return Ok(if exhausted.is_some() {
            ResultOutcome::Failed
        } else {
            ResultOutcome::Ignored
        });
    }

    let mut set = doc! {
        "status": if is_failure { "failed" } else { "completed" },
        "response": &stored_response,
        "response_chars": response_chars as i64,
        "completed_at": bson::DateTime::from_chrono(now),
        "expires_at": bson::DateTime::from_chrono(terminal_expiry(input.retention_days)),
        "updated_at": bson::DateTime::from_chrono(now),
    };
    set.insert("failure_reason", bson::Bson::Null);
    set.insert(
        "failure_detail",
        if is_failure {
            input.failure_detail
        } else {
            None
        },
    );
    set.insert("observed_model_switcher", input.observed_model_switcher);
    set.insert("observed_model_effort", input.observed_model_effort);
    if has_images {
        // Store bytes as BSON Binary (compact) — keeps the doc under 16 MB.
        let arr: Vec<bson::Bson> = stored_images
            .iter()
            .map(|im| {
                let mut d = doc! {
                    "mime": &im.mime,
                    "data": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: im.data.clone(),
                    },
                };
                if let Some(n) = &im.name {
                    d.insert("name", n);
                }
                bson::Bson::Document(d)
            })
            .collect();
        set.insert("images", arr);
    }
    if has_files {
        let arr: Vec<bson::Bson> = stored_files
            .iter()
            .map(|file| {
                bson::Bson::Document(doc! {
                    "name": &file.name,
                    "mime": &file.mime,
                    "data": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: file.data.clone(),
                    },
                })
            })
            .collect();
        set.insert("files", arr);
    }
    if is_failure {
        set.insert(
            "failure_reason",
            if trimmed.is_empty() {
                "empty_response".to_string()
            } else {
                worker_error.unwrap_or("extraction_failure").to_string()
            },
        );
    }
    if let Some(url) = input.chatgpt_url {
        set.insert("chatgpt_url", truncate_chars(url, MAX_URL_LEN));
    }
    if let Some(model) = input.model {
        set.insert("model_label", truncate_chars(model, MAX_MODEL_LABEL_LEN));
    }
    if let Some(v) = input.script_version {
        set.insert("worker_script_version", truncate_chars(v, 64));
    }

    let updated = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one_and_update(live_dispatch, doc! { "$set": set })
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?;

    upsert_worker_presence_in_session(
        db,
        mongo_session,
        pool,
        worker_label,
        WorkerPresenceInput {
            current_task_id: None,
            script_version: input.script_version,
            _page_url: None,
            authorized_worker: input.authorized_worker,
        },
    )
    .await?;

    let Some(task) = updated else {
        return Ok(ResultOutcome::Ignored);
    };

    if is_failure {
        record_failure_detail_in_session(db, mongo_session, pool, worker_label, &input).await?;
    }

    // Session bookkeeping: bump the turn and pin the conversation URL.
    if let Some(conv_id) = &task.conversation_id {
        let mut session_set = doc! {
            "last_task_id": &task.id,
            "updated_at": bson::DateTime::from_chrono(now),
        };
        if let Some(url) = input.chatgpt_url.filter(|u| !u.is_empty()) {
            session_set.insert("chatgpt_url", truncate_chars(url, MAX_URL_LEN));
        }
        db.collection::<OracleSession>(ORACLE_SESSIONS)
            .update_one(
                doc! { "_id": conv_id },
                doc! {
                    "$set": session_set,
                    "$inc": { "turn_count": 1 },
                },
            )
            .session(&mut *mongo_session)
            .await?;

        // Stamp the owning account on the first successful result: the
        // worker that produced it created the `/c/<id>` conversation, so
        // follow-ups must pin to it. `{ owner_worker_label: null }`
        // matches both unset and legacy-null docs; once stamped this is a
        // no-op, so the first account to answer keeps ownership.
        if !is_failure {
            db.collection::<OracleSession>(ORACLE_SESSIONS)
                .update_one(
                    doc! { "_id": conv_id, "owner_worker_label": null },
                    doc! { "$set": { "owner_worker_label": worker_label } },
                )
                .session(&mut *mongo_session)
                .await?;
        }
    }

    Ok(if is_failure {
        ResultOutcome::Failed
    } else {
        ResultOutcome::Completed
    })
}

fn transcript_pairs(turns: &[TranscriptTurn]) -> (Vec<(String, String)>, usize, usize) {
    let mut pairs = Vec::new();
    let mut ignored_leading_assistant = 0;
    let mut ignored_trailing_user = 0;
    let mut i = 0;
    while i < turns.len() {
        let role = turns[i].role.trim().to_ascii_lowercase();
        if role == "user" {
            if i + 1 < turns.len() && turns[i + 1].role.trim().eq_ignore_ascii_case("assistant") {
                pairs.push((
                    truncate_chars(&turns[i].text, MAX_RESPONSE_CHARS),
                    truncate_chars(&turns[i + 1].text, MAX_RESPONSE_CHARS),
                ));
                i += 2;
                continue;
            }
            ignored_trailing_user += 1;
        } else if role == "assistant" && pairs.is_empty() {
            ignored_leading_assistant += 1;
        }
        i += 1;
    }
    if pairs.len() > 200 {
        pairs.truncate(200);
    }
    (pairs, ignored_leading_assistant, ignored_trailing_user)
}

#[cfg(test)]
pub async fn worker_submit_transcript(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    turns: &[TranscriptTurn],
    chatgpt_url: Option<&str>,
    retention_days: u32,
) -> AppResult<TranscriptOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let transaction_chatgpt_url = chatgpt_url.map(str::to_owned);
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                turns,
                transaction_chatgpt_url,
                retention_days,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                turns,
                transaction_chatgpt_url,
                retention_days,
            )| {
                Box::pin(async move {
                    let turns = *turns;
                    let retention_days = *retention_days;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    let chatgpt_url = transaction_chatgpt_url.as_deref();
                    crate::services::api_key_mutation_service::transaction_result(
                        worker_submit_transcript_fenced_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            WorkerTranscriptInput {
                                authorized_worker: None,
                                turns,
                                chatgpt_url,
                                retention_days,
                                dispatch_attempt_id: None,
                            },
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[derive(Clone)]
pub struct WorkerTranscriptInput<'a> {
    pub authorized_worker: Option<&'a OracleWorker>,
    pub turns: &'a [TranscriptTurn],
    pub chatgpt_url: Option<&'a str>,
    pub retention_days: u32,
    pub dispatch_attempt_id: Option<&'a str>,
}

pub async fn worker_submit_transcript_fenced(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerTranscriptInput<'_>,
) -> AppResult<TranscriptOutcome> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                input,
            )| {
                Box::pin(async move {
                    let input = &*input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        worker_submit_transcript_fenced_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            input.clone(),
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn worker_submit_transcript_fenced_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    input: WorkerTranscriptInput<'_>,
) -> AppResult<TranscriptOutcome> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    validate_worker_label(worker_label)?;
    if let Some(worker) = input.authorized_worker {
        super::oracle_worker_enrollment_service::ensure_current_worker_in_session(
            db,
            mongo_session,
            worker,
        )
        .await?;
    }
    if let Some(url) = input.chatgpt_url.filter(|u| !u.is_empty()) {
        validate_attach_url(url)?;
    }

    let now = Utc::now();
    let (pairs, ignored_leading_assistant, ignored_trailing_user) = transcript_pairs(input.turns);
    tracing::debug!(
        task_id = %task_id,
        pool_id = %pool.id,
        pairs = pairs.len(),
        ignored_leading_assistant,
        ignored_trailing_user,
        "Oracle transcript paired"
    );

    let response = format!("[imported {} pairs]", pairs.len());
    let expires_at = terminal_expiry(input.retention_days);
    let mut claim_filter = doc! {
        "_id": task_id,
        "pool_id": &pool.id,
        "status": "dispatched",
        "assigned_worker_id": worker_label,
        "kind": "scrape",
    };
    if let Some(attempt_id) = input.dispatch_attempt_id {
        claim_filter.insert("dispatch_attempt_id", attempt_id);
    }
    let updated = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one_and_update(
            claim_filter,
            doc! { "$set": {
                "status": "completed",
                "response": &response,
                "response_chars": response.chars().count() as i64,
                "completed_at": bson::DateTime::from_chrono(now),
                "expires_at": bson::DateTime::from_chrono(expires_at),
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?;

    upsert_worker_presence_in_session(
        db,
        mongo_session,
        pool,
        worker_label,
        WorkerPresenceInput {
            current_task_id: None,
            script_version: None,
            _page_url: input.chatgpt_url,
            authorized_worker: input.authorized_worker,
        },
    )
    .await?;

    let Some(scrape_task) = updated else {
        return Ok(TranscriptOutcome::Ignored);
    };
    let Some(session_id) = scrape_task.conversation_id.clone() else {
        return Ok(TranscriptOutcome::Ignored);
    };

    let task_collection = db.collection::<OracleTask>(ORACLE_TASKS);
    let pair_count = pairs.len();
    let imported_expires_at = terminal_expiry(input.retention_days);
    let imported_tasks: Vec<OracleTask> = pairs
        .into_iter()
        .enumerate()
        .map(|(i, (user_text, assistant_text))| {
            let created_at = now - Duration::seconds((pair_count - i) as i64);
            let response_chars = assistant_text.chars().count() as u64;
            OracleTask {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                require_model_match: true,
                excluded_worker_ids: Vec::new(),
                reroute_count: 0,
                id: uuid::Uuid::new_v4().to_string(),
                pool_id: pool.id.clone(),
                submitter_user_id: scrape_task.submitter_user_id.clone(),
                kind: "prompt".to_string(),
                target_url: None,
                api_key_id: scrape_task.api_key_id.clone(),
                api_key_name: scrape_task.api_key_name.clone(),
                prompt: user_text,
                model_label: scrape_task.model_label.clone(),
                project_url: None,
                tag: scrape_task.tag.clone(),
                pdf_base64: None,
                pdf_name: None,
                attachment_base64: None,
                attachment_name: None,
                conversation_id: Some(session_id.clone()),
                is_followup: true,
                required_worker_label: None,
                client_ref: None,
                status: OracleTaskStatus::Completed,
                phase: None,
                phase_detail: None,
                phase_at: None,
                assigned_worker_id: Some(worker_label.to_string()),
                dispatched_at: scrape_task.dispatched_at,
                lease_expires_at: None,
                retry_count: 0,
                max_retries: DEFAULT_ORACLE_TASK_MAX_RETRIES,
                attempt_count: 0,
                dispatch_attempt_id: None,
                response: Some(assistant_text),
                response_chars: Some(response_chars),
                images: None,
                files: None,
                chatgpt_url: input
                    .chatgpt_url
                    .filter(|u| !u.is_empty())
                    .map(|u| truncate_chars(u, MAX_URL_LEN))
                    .or_else(|| scrape_task.chatgpt_url.clone()),
                failure_reason: None,
                worker_script_version: scrape_task.worker_script_version.clone(),
                completed_at: Some(now),
                expires_at: Some(imported_expires_at),
                created_at,
                updated_at: now,
            }
        })
        .collect();
    if !imported_tasks.is_empty() {
        task_collection
            .insert_many(imported_tasks)
            .session(&mut *mongo_session)
            .await?;
    }

    let mut session_set = doc! {
        "last_task_id": &scrape_task.id,
        "updated_at": bson::DateTime::from_chrono(now),
    };
    if let Some(url) = input.chatgpt_url.filter(|u| !u.is_empty()) {
        session_set.insert("chatgpt_url", truncate_chars(url, MAX_URL_LEN));
    }
    db.collection::<OracleSession>(ORACLE_SESSIONS)
        .update_one(
            doc! { "_id": &session_id },
            doc! {
                "$set": session_set,
                "$inc": { "turn_count": pair_count as i64 },
            },
        )
        .session(&mut *mongo_session)
        .await?;

    // The account that scraped the conversation physically owns its
    // `/c/<id>`; pin follow-ups (`oracle ask --conversation`) to it.
    db.collection::<OracleSession>(ORACLE_SESSIONS)
        .update_one(
            doc! { "_id": &session_id, "owner_worker_label": null },
            doc! { "$set": { "owner_worker_label": worker_label } },
        )
        .session(&mut *mongo_session)
        .await?;

    Ok(TranscriptOutcome::Imported { pairs: pair_count })
}

/// Pin the browser-side conversation URL mid-task (the worker calls this
/// as soon as the chat URL is known, before the result lands, so a
/// follow-up submitted concurrently can already navigate).
#[cfg(test)]
pub async fn pin_conversation_url(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    chatgpt_url: &str,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_task_id = task_id.to_owned();
    let transaction_chatgpt_url = chatgpt_url.to_owned();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                transaction_chatgpt_url,
            ),
            |mongo_session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_task_id,
                transaction_chatgpt_url,
            )| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let task_id = transaction_task_id.as_str();
                    let chatgpt_url = transaction_chatgpt_url.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        pin_conversation_url_in_session(
                            db,
                            mongo_session,
                            pool,
                            worker_label,
                            task_id,
                            chatgpt_url,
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
pub(crate) async fn pin_conversation_url_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    worker_label: &str,
    task_id: &str,
    chatgpt_url: &str,
) -> AppResult<()> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;

    pin_conversation_url_fenced_in_session(
        db,
        mongo_session,
        pool,
        PinConversationInput {
            worker_label,
            task_id,
            chatgpt_url,
            dispatch_attempt_id: None,
            authorized_worker: None,
        },
    )
    .await
}

#[derive(Clone, Copy)]
pub struct PinConversationInput<'a> {
    pub worker_label: &'a str,
    pub task_id: &'a str,
    pub chatgpt_url: &'a str,
    pub dispatch_attempt_id: Option<&'a str>,
    pub authorized_worker: Option<&'a OracleWorker>,
}

pub async fn pin_conversation_url_fenced(
    db: &mongodb::Database,
    pool: &OraclePool,
    input: PinConversationInput<'_>,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool, input),
            |session, (transaction_db, transaction_pool, input)| {
                Box::pin(async move {
                    let input = *input;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    crate::services::api_key_mutation_service::transaction_result(
                        pin_conversation_url_fenced_in_session(db, session, pool, input).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn pin_conversation_url_fenced_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    input: PinConversationInput<'_>,
) -> AppResult<()> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, true)
        .await?;
    if let Some(worker) = input.authorized_worker {
        super::oracle_worker_enrollment_service::ensure_current_worker_in_session(
            db,
            mongo_session,
            worker,
        )
        .await?;
    }
    let PinConversationInput {
        worker_label,
        task_id,
        chatgpt_url,
        dispatch_attempt_id,
        ..
    } = input;
    validate_worker_label(worker_label)?;
    if chatgpt_url.is_empty() || chatgpt_url.len() > MAX_URL_LEN {
        return Err(AppError::ValidationError(
            "chatgpt_url must be 1-2048 chars".to_string(),
        ));
    }
    let mut claim_filter = doc! {
        "_id": task_id,
        "pool_id": &pool.id,
        "status": "dispatched",
        "assigned_worker_id": worker_label,
    };
    if let Some(attempt_id) = dispatch_attempt_id {
        claim_filter.insert("dispatch_attempt_id", attempt_id);
    }
    let now = bson::DateTime::from_chrono(Utc::now());
    let task = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .find_one_and_update(
            claim_filter,
            doc! { "$set": { "chatgpt_url": chatgpt_url, "updated_at": now } },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .return_document(ReturnDocument::After)
                .build(),
        )
        .session(&mut *mongo_session)
        .await?
        .ok_or_else(|| AppError::OracleTaskNotFound(task_id.to_string()))?;
    if let Some(conv_id) = &task.conversation_id {
        db.collection::<OracleSession>(ORACLE_SESSIONS)
            .update_one(
                doc! { "_id": conv_id },
                doc! { "$set": { "chatgpt_url": chatgpt_url, "updated_at": now } },
            )
            .session(&mut *mongo_session)
            .await?;
    }
    Ok(())
}

#[derive(Debug, serde::Serialize)]
pub struct PoolStatus {
    pub bundle_version: String,
    pub outdated_workers: u64,
    pub queued: u64,
    pub dispatched: u64,
    pub max_workers: u32,
    pub active_workers: Vec<WorkerStatus>,
    /// "idle" | "running" | "queue_waiting_for_worker"
    pub diagnosis: String,
}

#[derive(Debug, serde::Serialize)]
pub struct WorkerStatus {
    pub last_error: Option<String>,
    pub cooldown_until: Option<String>,
    pub bundle_outdated: bool,
    pub worker_label: String,
    pub last_seen_secs_ago: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_version: Option<String>,
}

#[cfg(test)]
pub async fn pool_status(db: &mongodb::Database, pool: &OraclePool) -> AppResult<PoolStatus> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool),
            |mongo_session, (transaction_db, transaction_pool)| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    crate::services::api_key_mutation_service::transaction_result(
                        pool_status_in_session(db, mongo_session, pool).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
pub(crate) async fn pool_status_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
) -> AppResult<PoolStatus> {
    pool_status_with_retention_in_session(db, mongo_session, pool, 30).await
}

/// Returns consumer-facing queue and worker metadata without task bodies.
pub async fn pool_status_with_retention(
    db: &mongodb::Database,
    pool: &OraclePool,
    retention_days: u32,
) -> AppResult<PoolStatus> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let mut mongo_session = db.client().start_session().await?;
    mongo_session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool, retention_days),
            |mongo_session, (transaction_db, transaction_pool, retention_days)| {
                Box::pin(async move {
                    let retention_days = *retention_days;
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    crate::services::api_key_mutation_service::transaction_result(
                        pool_status_with_retention_in_session(
                            db,
                            mongo_session,
                            pool,
                            retention_days,
                        )
                        .await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn pool_status_with_retention_in_session(
    db: &mongodb::Database,
    mongo_session: &mut mongodb::ClientSession,
    pool: &OraclePool,
    retention_days: u32,
) -> AppResult<PoolStatus> {
    crate::services::oracle_mutation_service::lock_expected_pool(db, mongo_session, pool, false)
        .await?;

    requeue_expired_leases_in_session(db, mongo_session, &pool.id, retention_days).await?;
    settle_unroutable_capacity_tasks_in_session(db, mongo_session, &pool.id, retention_days)
        .await?;
    let queued = count_tasks_in_session(
        db,
        mongo_session,
        doc! { "pool_id": &pool.id, "status": "queued" },
    )
    .await?;
    let dispatched = count_tasks_in_session(
        db,
        mongo_session,
        doc! { "pool_id": &pool.id, "status": "dispatched" },
    )
    .await?;

    let now = Utc::now();
    let recent_cutoff = now - Duration::seconds(WORKER_RECENT_SECS);
    let workers: Vec<OracleWorker> = db
        .collection::<OracleWorker>(ORACLE_WORKERS)
        .find(doc! {
            "pool_id": &pool.id,
            "last_seen_at": { "$gte": bson::DateTime::from_chrono(recent_cutoff) },
        })
        .session(&mut *mongo_session)
        .await?
        .stream(&mut *mongo_session)
        .try_collect()
        .await?;
    let active_workers: Vec<WorkerStatus> = workers
        .into_iter()
        .map(|w| WorkerStatus {
            bundle_outdated: super::oracle_worker_bundle_service::bundle_outdated(
                w.script_version.as_deref(),
            ),
            last_error: w.last_error,
            cooldown_until: w.cooldown_until.map(|t| t.to_rfc3339()),
            worker_label: w.worker_label,
            last_seen_secs_ago: (now - w.last_seen_at).num_seconds().max(0),
            current_task_id: w.current_task_id,
            script_version: w.script_version,
        })
        .collect();

    let diagnosis = if queued > 0 && active_workers.is_empty() {
        "queue_waiting_for_worker"
    } else if queued > 0 || dispatched > 0 {
        "running"
    } else {
        "idle"
    };

    Ok(PoolStatus {
        bundle_version: super::oracle_worker_bundle_service::current_bundle()
            .version
            .to_string(),
        outdated_workers: active_workers.iter().filter(|w| w.bundle_outdated).count() as u64,
        queued,
        dispatched,
        max_workers: pool.max_workers,
        active_workers,
        diagnosis: diagnosis.to_string(),
    })
}

async fn queue_position(db: &mongodb::Database, task: &OracleTask) -> AppResult<u64> {
    if task.status != OracleTaskStatus::Queued {
        return Ok(0);
    }
    let ahead = db
        .collection::<OracleTask>(ORACLE_TASKS)
        .count_documents(doc! {
            "pool_id": &task.pool_id, "status": "queued",
            "created_at": {"$lt": bson::DateTime::from_chrono(task.created_at)},
        })
        .await?;
    Ok(ahead + 1)
}

#[cfg(test)]
async fn has_capacity_alternative(
    db: &mongodb::Database,
    pool_id: &str,
    excluded: &[String],
) -> AppResult<bool> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool_id, excluded),
            |session, (transaction_db, transaction_pool_id, excluded)| {
                Box::pin(async move {
                    let excluded = *excluded;
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    crate::services::api_key_mutation_service::transaction_result(
                        has_capacity_alternative_in_session(db, session, pool_id, excluded).await,
                    )
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
async fn settle_unroutable_capacity_tasks(
    db: &mongodb::Database,
    pool_id: &str,
    retention_days: u32,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool_id = pool_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run(
            (transaction_db, transaction_pool_id, retention_days),
            |session, (transaction_db, transaction_pool_id, retention_days)| {
                Box::pin(async move {
                    let retention_days = *retention_days;
                    let db = &*transaction_db;
                    let pool_id = transaction_pool_id.as_str();
                    let result = async {
                        crate::services::oracle_mutation_service::lock_pool(db, session, pool_id)
                            .await?;
                        settle_unroutable_capacity_tasks_in_session(
                            db,
                            session,
                            pool_id,
                            retention_days,
                        )
                        .await
                    }
                    .await;
                    crate::services::api_key_mutation_service::transaction_result(result)
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
async fn upsert_worker_presence(
    db: &mongodb::Database,
    pool: &OraclePool,
    worker_label: &str,
    current_task_id: Option<&str>,
    script_version: Option<&str>,
    page_url: Option<&str>,
    authorized_worker: Option<&OracleWorker>,
) -> AppResult<()> {
    let transaction_db = db.clone();
    let transaction_pool = pool.clone();
    let transaction_worker_label = worker_label.to_owned();
    let transaction_current_task_id = current_task_id.map(str::to_owned);
    let transaction_script_version = script_version.map(str::to_owned);
    let transaction_page_url = page_url.map(str::to_owned);
    let transaction_authorized_worker = authorized_worker.cloned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run(
            (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_current_task_id,
                transaction_script_version,
                transaction_page_url,
                transaction_authorized_worker,
            ),
            |session,
             (
                transaction_db,
                transaction_pool,
                transaction_worker_label,
                transaction_current_task_id,
                transaction_script_version,
                transaction_page_url,
                transaction_authorized_worker,
            )| {
                Box::pin(async move {
                    let db = &*transaction_db;
                    let pool = &*transaction_pool;
                    let worker_label = transaction_worker_label.as_str();
                    let current_task_id = transaction_current_task_id.as_deref();
                    let script_version = transaction_script_version.as_deref();
                    let page_url = transaction_page_url.as_deref();
                    let authorized_worker = transaction_authorized_worker.as_ref();
                    let result = async {
                        crate::services::oracle_mutation_service::lock_expected_pool(
                            db, session, pool, false,
                        )
                        .await?;
                        upsert_worker_presence_in_session(
                            db,
                            session,
                            pool,
                            worker_label,
                            WorkerPresenceInput {
                                current_task_id,
                                script_version,
                                _page_url: page_url,
                                authorized_worker,
                            },
                        )
                        .await
                    }
                    .await;
                    crate::services::api_key_mutation_service::transaction_result(result)
                })
            },
        )
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::oracle_pool::OraclePoolVisibility;
    use crate::test_utils::connect_test_database;

    fn submitter(user_id: &str) -> SubmitterIdentity {
        SubmitterIdentity {
            user_id: user_id.to_string(),
            api_key_id: None,
            api_key_name: None,
        }
    }

    fn result_input<'a>(
        response: &'a str,
        attempt: Option<&'a str>,
        detail: Option<&'a str>,
    ) -> WorkerResultInput<'a> {
        WorkerResultInput {
            response,
            dispatch_attempt_id: attempt,
            failure_detail: detail,
            observed_model_switcher: None,
            observed_model_effort: None,
            authorized_worker: None,
            images: vec![],
            files: vec![],
            chatgpt_url: None,
            model: None,
            script_version: None,
            retention_days: 30,
        }
    }

    #[test]
    fn oracle_failure_metadata_validation() {
        for value in [
            "page_crashed@waiting_response",
            "composer_not_found@page_ready",
            "worker_error",
        ] {
            assert!(valid_failure_detail(value));
        }
        assert!(valid_failure_detail(&format!(
            "{}@{}",
            "a".repeat(64),
            "b".repeat(40)
        )));
        for value in [
            "",
            "@phase",
            "code@",
            "code@phase@extra",
            "Code",
            "raw prompt",
            "https://chatgpt.com/c/private",
        ] {
            assert!(!valid_failure_detail(value));
        }
        assert!(!valid_failure_detail(&"a".repeat(65)));
        let mut input = result_input("answer", None, None);
        input.observed_model_switcher = Some("raw private label");
        assert!(validate_result_metadata(&input).is_err());
        input.observed_model_switcher = Some("gpt_6_pro");
        input.observed_model_effort = Some("pro_extended");
        assert!(validate_result_metadata(&input).is_ok());
    }

    #[test]
    fn oracle_generic_switcher_metadata_shape() {
        for value in [
            "gpt_6_1_pro",
            "gpt_7_pro",
            "gpt_5_5_pro",
            "gpt_60_pro",
            "gpt_999_999",
            "absent",
            "unrecognized",
        ] {
            assert!(valid_switcher_metadata(value), "{value}");
        }
        for value in [
            "GPT-6 Pro",
            "gpt_1000_pro",
            "gpt_6_1000",
            "gpt_6_1_2",
            "gpt__pro",
            "gpt_6_pro prose",
            "gpt_6\n",
        ] {
            assert!(!valid_switcher_metadata(value), "{value}");
        }
    }

    #[tokio::test]
    async fn oracle_busy_alternate_heartbeat_reroutes_and_preserves_model_evidence() {
        let Some(db) = connect_test_database("oracle_busy_alternate").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        let busy = submit_task(&db, &pool, &submitter(&owner), prompt_input("busy"))
            .await
            .unwrap()
            .task;
        claim_task(&db, &pool, "busy", None, None)
            .await
            .unwrap()
            .unwrap();
        let task = submit_task(&db, &pool, &submitter(&owner), prompt_input("pending"))
            .await
            .unwrap()
            .task;
        let claim = claim_task(&db, &pool, "limited", None, None)
            .await
            .unwrap()
            .unwrap();
        db.collection::<Document>(ORACLE_WORKERS).update_one(doc! {"worker_label":"busy"}, doc! {"$set": {
            "last_seen_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(WORKER_RECENT_SECS + 1))
        }}).await.unwrap();
        assert!(
            !has_capacity_alternative(&db, &pool.id, &["limited".into()])
                .await
                .unwrap()
        );
        super::super::oracle_worker_service::report_presence(
            &db,
            &pool,
            super::super::oracle_worker_service::WorkerPresenceInput {
                worker_label: "busy".into(),
                current_task_id: Some(busy.id),
                logged_in: Some(true),
                chrome_alive: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            has_capacity_alternative(&db, &pool.id, &["limited".into()])
                .await
                .unwrap()
        );
        let mut input = result_input(
            "ERROR: model_unavailable",
            claim.dispatch_attempt_id.as_deref(),
            Some("model_unavailable@selecting_model"),
        );
        input.observed_model_switcher = Some("gpt_5_5_pro");
        input.observed_model_effort = Some("unrecognized");
        assert_eq!(
            worker_submit_result(&db, &pool, "limited", &task.id, input)
                .await
                .unwrap(),
            ResultOutcome::Requeued
        );
        settle_unroutable_capacity_tasks(&db, &pool.id, 30)
            .await
            .unwrap();
        let stored = db
            .collection::<OracleTask>(ORACLE_TASKS)
            .find_one(doc! {"_id": &task.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, OracleTaskStatus::Queued);
        assert_eq!(stored.retry_count, 0);
        assert_eq!(
            stored.observed_model_switcher.as_deref(),
            Some("gpt_5_5_pro")
        );
        assert_eq!(
            stored.observed_model_effort.as_deref(),
            Some("unrecognized")
        );
        db.collection::<Document>(ORACLE_WORKERS).update_one(doc! {"worker_label":"busy"}, doc! {"$set": {
            "last_seen_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(WORKER_RECENT_SECS + 1))
        }}).await.unwrap();
        settle_unroutable_capacity_tasks(&db, &pool.id, 30)
            .await
            .unwrap();
        let stored = db
            .collection::<OracleTask>(ORACLE_TASKS)
            .find_one(doc! {"_id": &task.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, OracleTaskStatus::Failed);
        assert_eq!(
            stored.observed_model_switcher.as_deref(),
            Some("gpt_5_5_pro")
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oracle_presence_ignores_incoming_page_url_and_removes_legacy_value() {
        let Some(db) = connect_test_database("oracle_presence_url").await else {
            return;
        };
        let pool = test_pool(&uuid::Uuid::new_v4().to_string());
        seed_pool(&db, &pool).await;
        for heartbeat in [false, true] {
            db.collection::<Document>(ORACLE_WORKERS)
                .update_one(
                    doc! {"_id":worker_doc_id(&pool.id,"worker")},
                    doc! {"$set":{"page_url":"https://chatgpt.com/c/legacy-private"}},
                )
                .upsert(true)
                .await
                .unwrap();
            if heartbeat {
                super::super::oracle_worker_service::report_presence(
                    &db,
                    &pool,
                    super::super::oracle_worker_service::WorkerPresenceInput {
                        worker_label: "worker".into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            } else {
                upsert_worker_presence(
                    &db,
                    &pool,
                    "worker",
                    None,
                    None,
                    Some("https://chatgpt.com/c/incoming-private"),
                    None,
                )
                .await
                .unwrap();
            }
            let stored = db
                .collection::<Document>(ORACLE_WORKERS)
                .find_one(doc! {"_id":worker_doc_id(&pool.id,"worker")})
                .await
                .unwrap()
                .unwrap();
            assert!(!stored.contains_key("page_url"));
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oracle_capacity_exclusion_fifo_and_failure_detail() {
        let Some(db) = connect_test_database("oracle_capacity_fifo").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        // Establish live presence before enqueue.
        assert!(
            claim_task(&db, &pool, "alternate", None, None)
                .await
                .unwrap()
                .is_none()
        );
        let first = submit_task(&db, &pool, &submitter(&owner), prompt_input("one"))
            .await
            .unwrap()
            .task;
        let second = submit_task(&db, &pool, &submitter(&owner), prompt_input("two"))
            .await
            .unwrap()
            .task;
        let claim = claim_task(&db, &pool, "limited", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.task_id, first.id);
        let detail = "usage_limit_reached@waiting_response";
        let input = result_input(
            "ERROR: usage_limit_reached",
            claim.dispatch_attempt_id.as_deref(),
            Some(detail),
        );
        assert_eq!(
            worker_submit_result(&db, &pool, "limited", &first.id, input)
                .await
                .unwrap(),
            ResultOutcome::Requeued
        );
        let stored = db
            .collection::<OracleTask>(ORACLE_TASKS)
            .find_one(doc! { "_id": &first.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.retry_count, 0);
        assert_eq!(stored.reroute_count, 1);
        assert_eq!(stored.excluded_worker_ids, vec!["limited"]);
        assert_eq!(stored.failure_detail.as_deref(), Some(detail));
        let worker = db
            .collection::<OracleWorker>(ORACLE_WORKERS)
            .find_one(doc! { "_id": worker_doc_id(&pool.id, "limited") })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(worker.last_error.as_deref(), Some(detail));
        // Stale same-label dispatch cannot consume another reroute or overwrite attribution.
        assert_eq!(
            worker_submit_result(
                &db,
                &pool,
                "limited",
                &first.id,
                result_input(
                    "ERROR: model_unavailable",
                    claim.dispatch_attempt_id.as_deref(),
                    Some("model_unavailable@selecting_model")
                )
            )
            .await
            .unwrap(),
            ResultOutcome::Ignored
        );
        assert_eq!(
            claim_task(&db, &pool, "limited", None, None)
                .await
                .unwrap()
                .unwrap()
                .task_id,
            second.id
        );
        let alternate = claim_task(&db, &pool, "alternate", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(alternate.task_id, first.id);
        let mut input = result_input("answer", alternate.dispatch_attempt_id.as_deref(), None);
        input.observed_model_switcher = Some("gpt_6_pro");
        input.observed_model_effort = Some("pro_extended");
        assert_eq!(
            worker_submit_result(&db, &pool, "alternate", &first.id, input)
                .await
                .unwrap(),
            ResultOutcome::Completed
        );
        let completed = db
            .collection::<OracleTask>(ORACLE_TASKS)
            .find_one(doc! { "_id": &first.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            completed.observed_model_effort.as_deref(),
            Some("pro_extended")
        );
        assert!(completed.failure_detail.is_none());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oracle_capacity_terminal_without_recent_eligible_heartbeat_or_after_bound() {
        let Some(db) = connect_test_database("oracle_capacity_terminal").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        for scenario in ["absent", "stale", "cooldown", "draining", "pinned", "bound"] {
            db.collection::<Document>(ORACLE_WORKERS)
                .delete_many(doc! {})
                .await
                .unwrap();
            if scenario != "absent" {
                claim_task(&db, &pool, "alternate", None, None)
                    .await
                    .unwrap();
                let set = match scenario {
                    "stale" => {
                        doc! { "last_seen_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(WORKER_RECENT_SECS + 1)) }
                    }
                    "cooldown" => {
                        doc! { "cooldown_until": bson::DateTime::from_chrono(Utc::now() + Duration::minutes(15)) }
                    }
                    "draining" => doc! { "desired_state": "draining" },
                    _ => doc! { "logged_in": true },
                };
                db.collection::<Document>(ORACLE_WORKERS)
                    .update_one(doc! { "worker_label": "alternate" }, doc! { "$set": set })
                    .await
                    .unwrap();
            }
            let task = submit_task(&db, &pool, &submitter(&owner), prompt_input("one"))
                .await
                .unwrap()
                .task;
            if scenario == "bound" {
                db.collection::<Document>(ORACLE_TASKS)
                    .update_one(
                        doc! { "_id": &task.id },
                        doc! { "$set": { "reroute_count": MAX_CAPACITY_REROUTES } },
                    )
                    .await
                    .unwrap();
            }
            if scenario == "pinned" {
                db.collection::<Document>(ORACLE_TASKS)
                    .update_one(
                        doc! { "_id": &task.id },
                        doc! { "$set": { "required_worker_label": "limited" } },
                    )
                    .await
                    .unwrap();
            }
            let claim = claim_task(&db, &pool, "limited", None, None)
                .await
                .unwrap()
                .unwrap();
            let code = if scenario == "cooldown" {
                "usage_limit_reached"
            } else {
                "model_unavailable"
            };
            let response = format!("ERROR: {code}");
            let detail = format!("{code}@selecting_model");
            assert_eq!(
                worker_submit_result(
                    &db,
                    &pool,
                    "limited",
                    &task.id,
                    result_input(
                        &response,
                        claim.dispatch_attempt_id.as_deref(),
                        Some(&detail)
                    )
                )
                .await
                .unwrap(),
                ResultOutcome::Failed,
                "{scenario}"
            );
            let failed = db
                .collection::<OracleTask>(ORACLE_TASKS)
                .find_one(doc! { "_id": &task.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(failed.failure_reason.as_deref(), Some(code));
            assert_eq!(failed.failure_detail.as_deref(), Some(detail.as_str()));
            assert_eq!(failed.retry_count, 0);
            assert!(failed.expires_at.is_some());
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oracle_bundle_drift_counts_only_online_workers() {
        let Some(db) = connect_test_database("oracle_bundle_drift").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        let version = super::super::oracle_worker_bundle_service::current_bundle().version;
        for (label, version) in [
            ("current", Some(version)),
            ("old", Some("0.20.0+old")),
            ("legacy", None),
            ("offline", Some("old")),
        ] {
            claim_task(&db, &pool, label, version, None).await.unwrap();
        }
        db.collection::<Document>(ORACLE_WORKERS).update_one(doc! { "worker_label": "offline" }, doc! { "$set": { "last_seen_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(WORKER_RECENT_SECS + 1)) } }).await.unwrap();
        let status = pool_status(&db, &pool).await.unwrap();
        assert_eq!(status.active_workers.len(), 3);
        assert_eq!(status.outdated_workers, 2);
        assert_eq!(status.bundle_version, version);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oracle_reroute_does_not_park_when_alternate_disappears() {
        let Some(db) = connect_test_database("oracle_capacity_gone").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        claim_task(&db, &pool, "alternate", None, None)
            .await
            .unwrap();
        let task = submit_task(&db, &pool, &submitter(&owner), prompt_input("one"))
            .await
            .unwrap()
            .task;
        let claim = claim_task(&db, &pool, "limited", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            worker_submit_result(
                &db,
                &pool,
                "limited",
                &task.id,
                result_input(
                    "ERROR: model_unavailable",
                    claim.dispatch_attempt_id.as_deref(),
                    Some("model_unavailable@selecting_model")
                )
            )
            .await
            .unwrap(),
            ResultOutcome::Requeued
        );
        db.collection::<Document>(ORACLE_WORKERS)
            .delete_one(doc! { "worker_label": "alternate" })
            .await
            .unwrap();
        assert_eq!(pool_status(&db, &pool).await.unwrap().queued, 0);
        let failed = db
            .collection::<OracleTask>(ORACLE_TASKS)
            .find_one(doc! { "_id": &task.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.status, OracleTaskStatus::Failed);
        assert_eq!(failed.failure_reason.as_deref(), Some("model_unavailable"));
        assert_eq!(
            failed.failure_detail.as_deref(),
            Some("model_unavailable@selecting_model")
        );
        assert_eq!(failed.retry_count, 0);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oracle_model_match_override_is_frozen_at_submission() {
        let Some(db) = connect_test_database("oracle_model_override").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        let strict = submit_task(&db, &pool, &submitter(&owner), prompt_input("strict"))
            .await
            .unwrap()
            .task;
        let mut input = prompt_input("permissive");
        input.require_model_match = Some(false);
        let permissive = submit_task(&db, &pool, &submitter(&owner), input)
            .await
            .unwrap()
            .task;
        pool.require_model_match = false;
        let first = claim_task(&db, &pool, "one", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.task_id, strict.id);
        assert!(first.require_model_match);
        let second = claim_task(&db, &pool, "two", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.task_id, permissive.id);
        assert!(!second.require_model_match);
        db.drop().await.unwrap();
    }

    fn prompt_input(prompt: &str) -> SubmitTaskInput {
        SubmitTaskInput {
            prompt: prompt.to_string(),
            ..Default::default()
        }
    }

    fn test_pool(owner: &str) -> OraclePool {
        let now = Utc::now();
        OraclePool {
            deleted_at: None,
            lifecycle_version: 0,
            installation_epoch: 0,
            deletion_cleanup_pending: false,
            require_model_match: true,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: owner.to_string(),
            slug: format!("pool-{}", &uuid::Uuid::new_v4().to_string()[..8]),
            name: "Test Pool".to_string(),
            description: None,
            visibility: OraclePoolVisibility::Platform,
            worker_token_hash: "h".repeat(64),
            chatgpt_project_url: Some("https://chatgpt.com/g/g-p-x/project".to_string()),
            default_model_label: Some("chatgpt-6-pro".to_string()),
            allow_extract: false,
            max_workers: 2,
            max_queue_length: 3,
            per_user_max_inflight: 2,
            task_timeout_secs: 3600,
            is_active: true,
            created_at: now,
            updated_at: now,
        }
    }

    /// Persist the pool so the non-submitter ACL path (which re-fetches the
    /// pool from the DB) sees it, as it always would in production.
    async fn seed_person(db: &mongodb::Database, id: &str) {
        let user = crate::test_utils::test_user(id, crate::models::user::UserType::Person);
        db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! {"_id":id},
                doc! {"$setOnInsert":bson::to_document(&user).unwrap()},
            )
            .upsert(true)
            .await
            .unwrap();
    }
    async fn seed_pool(db: &mongodb::Database, pool: &OraclePool) {
        db.collection::<Document>(ORACLE_TASKS)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {"pool_id":1,"submitter_user_id":1,"client_ref":1})
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! {"client_ref":{"$exists":true}})
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        seed_person(db, &pool.user_id).await;
        db.collection::<OraclePool>(crate::models::oracle_pool::COLLECTION_NAME)
            .insert_one(pool)
            .await
            .unwrap();
    }

    #[test]
    fn submit_validation() {
        assert!(validate_submit_input(&prompt_input("hello")).is_ok());
        assert!(validate_submit_input(&prompt_input("")).is_err());
        assert!(validate_submit_input(&prompt_input("   ")).is_err());

        let oversized_pdf = SubmitTaskInput {
            pdf_base64: Some("x".repeat(MAX_PDF_BASE64_BYTES + 1)),
            pdf_name: Some("a.pdf".to_string()),
            ..prompt_input("p")
        };
        assert!(matches!(
            validate_submit_input(&oversized_pdf),
            Err(AppError::OraclePayloadTooLarge(_))
        ));

        let pdf_without_name = SubmitTaskInput {
            pdf_base64: Some("abcd".to_string()),
            ..prompt_input("p")
        };
        assert!(validate_submit_input(&pdf_without_name).is_err());

        // Mirror the pdf checks for the general --attach-file path.
        let oversized_attachment = SubmitTaskInput {
            attachment_base64: Some("x".repeat(MAX_PDF_BASE64_BYTES + 1)),
            attachment_name: Some("a.png".to_string()),
            ..prompt_input("p")
        };
        assert!(matches!(
            validate_submit_input(&oversized_attachment),
            Err(AppError::OraclePayloadTooLarge(_))
        ));

        let attachment_without_name = SubmitTaskInput {
            attachment_base64: Some("abcd".to_string()),
            ..prompt_input("p")
        };
        assert!(validate_submit_input(&attachment_without_name).is_err());

        let long_client_ref = SubmitTaskInput {
            client_ref: Some("c".repeat(129)),
            ..prompt_input("p")
        };
        assert!(validate_submit_input(&long_client_ref).is_err());

        let project_override = SubmitTaskInput {
            project_url: Some("https://chatgpt.com/g/g-p-y/project".to_string()),
            ..prompt_input("p")
        };
        assert!(validate_submit_input(&project_override).is_ok());

        let insecure_project = SubmitTaskInput {
            project_url: Some("http://chatgpt.com/g/g-p-y/project".to_string()),
            ..prompt_input("p")
        };
        assert!(matches!(
            validate_submit_input(&insecure_project),
            Err(AppError::ValidationError(_))
        ));

        let long_project = SubmitTaskInput {
            project_url: Some(format!("https://{}", "x".repeat(MAX_PROJECT_URL_LEN))),
            ..prompt_input("p")
        };
        assert!(matches!(
            validate_submit_input(&long_project),
            Err(AppError::ValidationError(_))
        ));
    }

    #[test]
    fn decode_result_images_validates_mime_caps_and_base64() {
        use base64::Engine;
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);

        // Valid image: kept, name truncated/echoed.
        // Non-image mime: dropped. Bad base64: dropped.
        // Over per-image cap: dropped.
        let imgs = vec![
            ResultImage {
                mime: "image/png".to_string(),
                data_base64: b64(b"\x89PNGabc"),
                name: Some("apple.png".to_string()),
            },
            ResultImage {
                mime: "application/pdf".to_string(),
                data_base64: b64(b"%PDF-1.7"),
                name: None,
            },
            ResultImage {
                mime: "image/jpeg".to_string(),
                data_base64: "not%%%base64".to_string(),
                name: None,
            },
            ResultImage {
                mime: "image/png".to_string(),
                data_base64: b64(&vec![0u8; MAX_RESULT_IMAGE_BYTES + 1]),
                name: None,
            },
        ];
        let mut artifact_total = 0;
        let out = decode_result_images(imgs, &mut artifact_total);
        assert_eq!(out.len(), 1, "only the one valid image survives");
        assert_eq!(out[0].mime, "image/png");
        assert_eq!(out[0].data, b"\x89PNGabc");
        assert_eq!(out[0].name.as_deref(), Some("apple.png"));
    }

    #[test]
    fn decode_result_images_enforces_count_and_total_caps() {
        use base64::Engine;
        // Count cap: more than MAX_RESULT_IMAGES tiny images → truncated.
        let many: Vec<ResultImage> = (0..(MAX_RESULT_IMAGES + 5))
            .map(|_| ResultImage {
                mime: "image/png".to_string(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(b"x"),
                name: None,
            })
            .collect();
        let mut artifact_total = 0;
        assert_eq!(
            decode_result_images(many, &mut artifact_total).len(),
            MAX_RESULT_IMAGES
        );

        // Total-bytes cap: two large images exceed 9 MiB, so the second drops.
        let half = MAX_RESULT_IMAGES_TOTAL_BYTES / 2 + 1_000_000;
        let big: Vec<ResultImage> = (0..2)
            .map(|_| ResultImage {
                mime: "image/png".to_string(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(vec![1u8; half]),
                name: None,
            })
            .collect();
        let mut artifact_total = 0;
        assert_eq!(decode_result_images(big, &mut artifact_total).len(), 1);
    }

    #[test]
    fn decode_result_files_validates_and_sanitizes() {
        use base64::Engine;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let files = vec![
            ResultFile {
                name: "../private/result.json".to_string(),
                mime: "application/json".to_string(),
                data_base64: encode(br#"{"ok":true}"#),
            },
            ResultFile {
                name: "bad.bin".to_string(),
                mime: "application/octet-stream\nspoofed".to_string(),
                data_base64: encode(b"bad"),
            },
            ResultFile {
                name: "bad.bin".to_string(),
                mime: "application/octet-stream".to_string(),
                data_base64: "not%%%base64".to_string(),
            },
        ];
        let mut artifact_total = 0;
        let decoded = decode_result_files(files, &mut artifact_total);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].name, "_private_result.json");
        assert_eq!(decoded[0].mime, "application/json");
        assert_eq!(decoded[0].data, br#"{"ok":true}"#);
    }

    #[test]
    fn result_files_enforce_count_and_combined_artifact_caps() {
        use base64::Engine;
        let many = (0..(MAX_RESULT_FILES + 3))
            .map(|index| ResultFile {
                name: format!("file_{index}"),
                mime: "custom/result".to_string(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(b"x"),
            })
            .collect();
        let mut artifact_total = 0;
        assert_eq!(
            decode_result_files(many, &mut artifact_total).len(),
            MAX_RESULT_FILES
        );

        let image_bytes = MAX_RESULT_ARTIFACTS_TOTAL_BYTES / 2 + 1;
        let mut artifact_total = 0;
        let images = decode_result_images(
            vec![ResultImage {
                mime: "image/png".to_string(),
                data_base64: base64::engine::general_purpose::STANDARD
                    .encode(vec![0u8; image_bytes]),
                name: None,
            }],
            &mut artifact_total,
        );
        let files = decode_result_files(
            vec![ResultFile {
                name: "result.bin".to_string(),
                mime: "application/octet-stream".to_string(),
                data_base64: base64::engine::general_purpose::STANDARD
                    .encode(vec![0u8; image_bytes]),
            }],
            &mut artifact_total,
        );
        assert_eq!(images.len(), 1);
        assert!(files.is_empty(), "files share the image byte budget");
    }

    #[test]
    fn worker_label_validation() {
        assert!(validate_worker_label("tab_1").is_ok());
        assert!(validate_worker_label("bedc-2").is_ok());
        assert!(validate_worker_label("").is_err());
        assert!(validate_worker_label("has space").is_err());
        assert!(validate_worker_label(&"x".repeat(65)).is_err());
    }

    #[test]
    fn validate_extract_url_accepts_public_http_url() {
        assert!(validate_extract_url("https://example.com/path?q=1").is_ok());
    }

    #[test]
    fn validate_extract_url_rejects_blocked_hosts_and_schemes() {
        for url in [
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://localhost:3001/",
            "http://10.0.0.5/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://metadata.google.internal/",
            "http://192.168.1.1/",
            "https://foo.local/",
            "http://100.64.0.1/",
            "file:///etc/passwd",
            "ftp://x/",
            "https://user:pass@example.com/",
        ] {
            assert!(
                matches!(validate_extract_url(url), Err(AppError::ValidationError(msg)) if msg == "url host is not allowed"),
                "expected {url} to be rejected"
            );
        }
    }

    #[test]
    fn conversation_id_shape() {
        let id = mint_conversation_id();
        assert!(id.starts_with("conv_"));
        assert_eq!(id.len(), "conv_".len() + 16);
    }

    #[test]
    fn oracle_relay_billing_policy_is_explicit_exemption() {
        assert_eq!(
            ORACLE_RELAY_BILLING_POLICY,
            "exempt_user_supplied_browser_capacity"
        );
    }

    #[test]
    fn truncate_chars_respects_char_boundaries() {
        assert_eq!(truncate_chars("héllo", 2), "hé");
        assert_eq!(truncate_chars("短", 5), "短");
    }

    #[tokio::test]
    async fn fifo_claim_lease_and_result_lifecycle() {
        let Some(db) = connect_test_database("oracle_task_lifecycle").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;

        // Two tasks from one submitter (inflight cap is 2).
        let first = submit_task(&db, &pool, &submitter(&owner), prompt_input("first"))
            .await
            .unwrap();
        assert_eq!(first.queue_position, 1);
        let second = submit_task(&db, &pool, &submitter(&owner), prompt_input("second"))
            .await
            .unwrap();
        assert_eq!(second.queue_position, 2);

        // Per-user inflight quota blocks the third.
        let third = submit_task(&db, &pool, &submitter(&owner), prompt_input("third")).await;
        assert!(matches!(third, Err(AppError::OracleQuotaExceeded(_))));

        // FIFO: worker claims the oldest first.
        let claimed = claim_task(&db, &pool, "tab_1", Some("v1"), None)
            .await
            .unwrap()
            .expect("task available");
        assert_eq!(claimed.task_id, first.task.id);
        assert_eq!(
            claimed.required_project_url.as_deref(),
            Some("https://chatgpt.com/g/g-p-x/project")
        );
        assert_eq!(claimed.model.as_deref(), Some("chatgpt-6-pro"));

        // Idempotent re-claim returns the same task (tab reload survival).
        let resumed = claim_task(&db, &pool, "tab_1", Some("v1"), None)
            .await
            .unwrap()
            .expect("resume");
        assert_eq!(resumed.task_id, first.task.id);

        // Heartbeat refreshes the lease and records phase.
        let ack = worker_ack(
            &db,
            &pool,
            "tab_1",
            &first.task.id,
            WorkerAckInput {
                authorized_worker: None,
                phase: Some("waiting_response"),
                phase_detail: Some("elapsed=60s"),
                script_version: Some("v1"),
                page_url: None,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(ack, AckOutcome::Ok);

        // Second worker claims the second task.
        let claimed2 = claim_task(&db, &pool, "tab_2", None, None)
            .await
            .unwrap()
            .expect("second task");
        assert_eq!(claimed2.task_id, second.task.id);

        // Pool at max_workers=2: a third worker idles.
        let idle = claim_task(&db, &pool, "tab_3", None, None).await.unwrap();
        assert!(idle.is_none());

        // Result lands; consumer sees completed.
        let outcome = worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &first.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "The answer is 42.",
                images: vec![],
                files: vec![],
                chatgpt_url: Some("https://chatgpt.com/c/abc"),
                model: Some("chatgpt-6-pro"),
                script_version: Some("v1"),
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ResultOutcome::Completed);
        let (done, _) = get_task_for_consumer(&db, &owner, &first.task.id)
            .await
            .unwrap();
        assert_eq!(done.status, OracleTaskStatus::Completed);
        assert_eq!(done.response.as_deref(), Some("The answer is 42."));
        assert!(done.expires_at.is_some());

        // ERROR-prefixed result marks failed.
        let fail = worker_submit_result(
            &db,
            &pool,
            "tab_2",
            &second.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "ERROR: Response too short or empty",
                images: vec![],
                files: vec![],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(fail, ResultOutcome::Failed);
        let (failed, _) = get_task_for_consumer(&db, &owner, &second.task.id)
            .await
            .unwrap();
        assert_eq!(failed.status, OracleTaskStatus::Failed);
        assert_eq!(failed.failure_reason.as_deref(), Some("extraction_failure"));

        // Late duplicate result for a terminal task is ignored.
        let late = worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &first.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "stale",
                images: vec![],
                files: vec![],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(late, ResultOutcome::Ignored);

        // A valid file is sufficient to complete an otherwise empty turn.
        use base64::Engine;
        let file_task = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            prompt_input("write a result file"),
        )
        .await
        .unwrap();
        claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("file task claim");
        let file_outcome = worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &file_task.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "",
                images: vec![],
                files: vec![ResultFile {
                    name: "result.json".to_string(),
                    mime: "application/json".to_string(),
                    data_base64: base64::engine::general_purpose::STANDARD
                        .encode(br#"{"verdict":"reject"}"#),
                }],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(file_outcome, ResultOutcome::Completed);
        let (file_done, _) = get_task_for_consumer(&db, &owner, &file_task.task.id)
            .await
            .unwrap();
        let stored_files = file_done.files.expect("stored files");
        assert_eq!(stored_files.len(), 1);
        assert_eq!(stored_files[0].name, "result.json");
        assert_eq!(stored_files[0].data, br#"{"verdict":"reject"}"#);

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn worker_payload_uses_task_project_url_before_pool_default() {
        let Some(db) = connect_test_database("oracle_task_project_url").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 3;
        seed_pool(&db, &pool).await;

        let override_url = "https://chatgpt.com/g/g-p-task/project".to_string();
        let with_override = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                project_url: Some(override_url.clone()),
                ..prompt_input("use task project")
            },
        )
        .await
        .unwrap();
        assert_eq!(
            with_override.task.project_url.as_deref(),
            Some(override_url.as_str())
        );

        let without_override = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            prompt_input("use pool project"),
        )
        .await
        .unwrap();
        assert!(without_override.task.project_url.is_none());

        let claimed_override = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("override task");
        assert_eq!(claimed_override.task_id, with_override.task.id);
        assert_eq!(
            claimed_override.required_project_url.as_deref(),
            Some(override_url.as_str())
        );

        let claimed_default = claim_task(&db, &pool, "tab_2", None, None)
            .await
            .unwrap()
            .expect("fallback task");
        assert_eq!(claimed_default.task_id, without_override.task.id);
        assert_eq!(
            claimed_default.required_project_url.as_deref(),
            pool.chatgpt_project_url.as_deref()
        );

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn submit_task_is_billing_exempt_and_writes_no_usage_meter_rows() {
        let Some(db) = connect_test_database("oracle_task_billing_exempt").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;

        submit_task(&db, &pool, &submitter(&owner), prompt_input("oracle task"))
            .await
            .expect("oracle task submits");

        let usage_rows = db
            .collection::<crate::models::usage_meter::UsageMeterRow>(
                crate::models::usage_meter::COLLECTION_NAME,
            )
            .count_documents(doc! {})
            .await
            .expect("count usage rows");

        assert_eq!(
            usage_rows, 0,
            "oracle relay tasks are explicitly exempt from usage_meter billing"
        );

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn lease_expiry_requeues_to_front() {
        let Some(db) = connect_test_database("oracle_task_lease").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 3;
        seed_pool(&db, &pool).await;

        let old = submit_task(&db, &pool, &submitter(&owner), prompt_input("old"))
            .await
            .unwrap();
        let newer = submit_task(&db, &pool, &submitter(&owner), prompt_input("newer"))
            .await
            .unwrap();

        let claimed = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("claim old");
        assert_eq!(claimed.task_id, old.task.id);
        assert_eq!(claimed.attempts, 1);
        assert_eq!(claimed.retry_count, 0);

        // Force the lease into the past (simulates a dead tab).
        db.collection::<OracleTask>(ORACLE_TASKS)
            .update_one(
                doc! { "_id": &old.task.id },
                doc! { "$set": { "lease_expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(5)) } },
            )
            .await
            .unwrap();

        // A different worker claims: the expired task is requeued and wins
        // (front of FIFO via original created_at), not the newer task.
        let reclaimed = claim_task(&db, &pool, "tab_2", None, None)
            .await
            .unwrap()
            .expect("reclaim");
        assert_eq!(reclaimed.task_id, old.task.id);
        assert_eq!(reclaimed.attempts, 2);
        assert_eq!(reclaimed.retry_count, 1);

        // The original worker's stale heartbeat now reports Cancelled.
        let stale_ack = worker_ack(
            &db,
            &pool,
            "tab_1",
            &old.task.id,
            WorkerAckInput {
                authorized_worker: None,
                phase: None,
                phase_detail: None,
                script_version: None,
                page_url: None,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(stale_ack, AckOutcome::Cancelled);

        // And its stale result is dropped.
        let stale_result = worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &old.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "from dead tab",
                images: vec![],
                files: vec![],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(stale_result, ResultOutcome::Ignored);

        // The newer task is still queued, untouched.
        let (newer_task, pos) = get_task_for_consumer(&db, &owner, &newer.task.id)
            .await
            .unwrap();
        assert_eq!(newer_task.status, OracleTaskStatus::Queued);
        assert_eq!(pos, 1);

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn lease_expiry_stops_after_retry_budget() {
        let Some(db) = connect_test_database("oracle_task_retry_budget").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;

        let submitted = submit_task(&db, &pool, &submitter(&owner), prompt_input("bounded"))
            .await
            .unwrap();
        db.collection::<OracleTask>(ORACLE_TASKS)
            .update_one(
                doc! { "_id": &submitted.task.id },
                doc! { "$set": { "max_retries": 1_i64, "observed_model_switcher": "gpt_6_1_pro", "observed_model_effort": "pro_extended" } },
            )
            .await
            .unwrap();

        let first = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("first attempt");
        assert_eq!(first.attempts, 1);

        for worker in ["tab_2", "tab_3"] {
            db.collection::<OracleTask>(ORACLE_TASKS)
                .update_one(
                    doc! { "_id": &submitted.task.id },
                    doc! { "$set": { "lease_expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(5)) } },
                )
                .await
                .unwrap();
            let claimed = claim_task(&db, &pool, worker, None, None).await.unwrap();
            if worker == "tab_2" {
                let retry = claimed.expect("one retry remains");
                assert_eq!(retry.attempts, 2);
                assert_eq!(retry.retry_count, 1);
            } else {
                assert!(
                    claimed.is_none(),
                    "retry exhaustion must not dispatch again"
                );
            }
        }

        let (failed, _) = get_task_for_consumer(&db, &owner, &submitted.task.id)
            .await
            .unwrap();
        assert_eq!(failed.status, OracleTaskStatus::Failed);
        assert_eq!(
            failed.failure_reason.as_deref(),
            Some("infrastructure_retry_exhausted")
        );
        assert_eq!(failed.retry_count, 1);
        assert_eq!(
            failed.observed_model_switcher.as_deref(),
            Some("gpt_6_1_pro")
        );
        assert_eq!(
            failed.observed_model_effort.as_deref(),
            Some("pro_extended")
        );
        assert_eq!(failed.attempt_count, 2);
        assert!(failed.expires_at.is_some());

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn reported_browser_failure_consumes_infrastructure_retry_budget() {
        let Some(db) = connect_test_database("oracle_task_reported_infra_failure").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;

        let submitted = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            prompt_input("recover browser"),
        )
        .await
        .unwrap();
        db.collection::<OracleTask>(ORACLE_TASKS)
            .update_one(
                doc! { "_id": &submitted.task.id },
                doc! { "$set": { "max_retries": 1_i64 } },
            )
            .await
            .unwrap();

        let first = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("first attempt");
        let requeued = worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &submitted.task.id,
            WorkerResultInput {
                failure_detail: Some("page_crashed@page_ready"),
                observed_model_switcher: Some("gpt_6_1_pro"),
                observed_model_effort: Some("pro_extended"),
                authorized_worker: None,
                response: "ERROR: browser_recovery_exhausted",
                images: vec![],
                files: vec![],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: first.dispatch_attempt_id.as_deref(),
            },
        )
        .await
        .unwrap();
        assert_eq!(requeued, ResultOutcome::Requeued);
        let (retrying, _) = get_task_for_consumer(&db, &owner, &submitted.task.id)
            .await
            .unwrap();
        assert_eq!(retrying.status, OracleTaskStatus::Queued);
        assert_eq!(retrying.retry_count, 1);
        assert_eq!(
            retrying.observed_model_switcher.as_deref(),
            Some("gpt_6_1_pro")
        );
        assert_eq!(
            retrying.observed_model_effort.as_deref(),
            Some("pro_extended")
        );
        assert_eq!(
            retrying.failure_detail.as_deref(),
            Some("page_crashed@page_ready")
        );

        let second = claim_task(&db, &pool, "tab_2", None, None)
            .await
            .unwrap()
            .expect("second attempt");
        let exhausted = worker_submit_result(
            &db,
            &pool,
            "tab_2",
            &submitted.task.id,
            WorkerResultInput {
                failure_detail: Some("page_crashed@page_ready"),
                observed_model_switcher: Some("gpt_6_1_pro"),
                observed_model_effort: Some("pro_extended"),
                authorized_worker: None,
                response: "ERROR: browser_recovery_exhausted",
                images: vec![],
                files: vec![],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: second.dispatch_attempt_id.as_deref(),
            },
        )
        .await
        .unwrap();
        assert_eq!(exhausted, ResultOutcome::Failed);
        let (failed, _) = get_task_for_consumer(&db, &owner, &submitted.task.id)
            .await
            .unwrap();
        assert_eq!(failed.status, OracleTaskStatus::Failed);
        assert_eq!(failed.attempt_count, 2);
        assert_eq!(failed.retry_count, 1);
        assert_eq!(
            failed.observed_model_switcher.as_deref(),
            Some("gpt_6_1_pro")
        );
        assert_eq!(
            failed.observed_model_effort.as_deref(),
            Some("pro_extended")
        );
        assert_eq!(
            failed.failure_detail.as_deref(),
            Some("page_crashed@page_ready")
        );
        assert_eq!(
            failed.failure_reason.as_deref(),
            Some("infrastructure_retry_exhausted")
        );

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn attempt_id_fences_stale_same_label_ack_and_result() {
        let Some(db) = connect_test_database("oracle_task_attempt_fence").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;

        let submitted = submit_task(&db, &pool, &submitter(&owner), prompt_input("fenced"))
            .await
            .unwrap();
        let first = claim_task(&db, &pool, "stable-label", None, None)
            .await
            .unwrap()
            .expect("first attempt");
        let first_attempt = first.dispatch_attempt_id.expect("attempt fence");

        db.collection::<OracleTask>(ORACLE_TASKS)
            .update_one(
                doc! { "_id": &submitted.task.id },
                doc! { "$set": { "lease_expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(5)) } },
            )
            .await
            .unwrap();
        let second = claim_task(&db, &pool, "stable-label", None, None)
            .await
            .unwrap()
            .expect("replacement attempt");
        let second_attempt = second.dispatch_attempt_id.expect("new attempt fence");
        assert_ne!(first_attempt, second_attempt);

        let stale_ack = worker_ack_fenced(
            &db,
            &pool,
            "stable-label",
            &submitted.task.id,
            WorkerAckInput {
                authorized_worker: None,
                phase: None,
                phase_detail: None,
                script_version: None,
                page_url: None,
                dispatch_attempt_id: Some(&first_attempt),
            },
        )
        .await
        .unwrap();
        assert_eq!(stale_ack, AckOutcome::Cancelled);

        let stale_result = worker_submit_result_fenced(
            &db,
            &pool,
            "stable-label",
            &submitted.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "stale answer",
                images: vec![],
                files: vec![],
                chatgpt_url: None,
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: Some(&first_attempt),
            },
        )
        .await
        .unwrap();
        assert_eq!(stale_result, ResultOutcome::Ignored);

        let current_ack = worker_ack_fenced(
            &db,
            &pool,
            "stable-label",
            &submitted.task.id,
            WorkerAckInput {
                authorized_worker: None,
                phase: None,
                phase_detail: None,
                script_version: None,
                page_url: None,
                dispatch_attempt_id: Some(&second_attempt),
            },
        )
        .await
        .unwrap();
        assert_eq!(current_ack, AckOutcome::Ok);

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn sessions_continue_and_pin() {
        let Some(db) = connect_test_database("oracle_task_sessions").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let stranger = uuid::Uuid::new_v4().to_string();
        seed_person(&db, &stranger).await;
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 5;
        seed_pool(&db, &pool).await;

        // Open a session.
        let t1 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(String::new()),
                ..prompt_input("turn one")
            },
        )
        .await
        .unwrap();
        let conv_id = t1.task.conversation_id.clone().expect("conv id minted");
        assert!(conv_id.starts_with("conv_"));
        assert!(!t1.task.is_followup);

        // Worker completes turn 1 and pins the chat URL.
        let claimed = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("claim");
        assert!(claimed.conversation_url.is_none());
        pin_conversation_url(
            &db,
            &pool,
            "tab_1",
            &t1.task.id,
            "https://chatgpt.com/c/xyz",
        )
        .await
        .unwrap();
        worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &t1.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "turn one answer",
                images: vec![],
                files: vec![],
                chatgpt_url: Some("https://chatgpt.com/c/xyz"),
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();

        // A stranger cannot continue the session.
        let hijack = submit_task(
            &db,
            &pool,
            &submitter(&stranger),
            SubmitTaskInput {
                conversation_id: Some(conv_id.clone()),
                ..prompt_input("hijack")
            },
        )
        .await;
        assert!(matches!(hijack, Err(AppError::Forbidden(_))));

        // Owner continues; the worker payload carries the pinned URL.
        let t2 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(conv_id.clone()),
                ..prompt_input("turn two")
            },
        )
        .await
        .unwrap();
        assert!(t2.task.is_followup);
        let claimed2 = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("claim turn two");
        assert_eq!(claimed2.task_id, t2.task.id);
        assert_eq!(
            claimed2.conversation_url.as_deref(),
            Some("https://chatgpt.com/c/xyz")
        );

        // Unknown session id.
        let missing = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some("conv_doesnotexist00".to_string()),
                ..prompt_input("nope")
            },
        )
        .await;
        assert!(matches!(missing, Err(AppError::OracleSessionNotFound(_))));

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn single_shot_reclaim_carries_pinned_url_and_rejects_stale_pin() {
        let Some(db) = connect_test_database("oracle_task_single_shot_resume_url").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        let submitted = submit_task(&db, &pool, &submitter(&owner), prompt_input("resume me"))
            .await
            .unwrap();
        let first = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("first claim");
        let first_attempt = first.dispatch_attempt_id.expect("first attempt");
        pin_conversation_url_fenced(
            &db,
            &pool,
            PinConversationInput {
                worker_label: "tab_1",
                task_id: &submitted.task.id,
                chatgpt_url: "https://chatgpt.com/c/resume-one-shot",
                dispatch_attempt_id: Some(&first_attempt),
                authorized_worker: None,
            },
        )
        .await
        .unwrap();
        let reclaimed = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("idempotent reclaim");
        assert_eq!(
            reclaimed.conversation_url.as_deref(),
            Some("https://chatgpt.com/c/resume-one-shot")
        );

        db.collection::<OracleTask>(ORACLE_TASKS)
            .update_one(
                doc! { "_id": &submitted.task.id },
                doc! { "$set": {
                    "lease_expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1))
                } },
            )
            .await
            .unwrap();
        let replacement = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("replacement claim");
        assert_ne!(
            replacement.dispatch_attempt_id.as_deref(),
            Some(first_attempt.as_str())
        );
        let stale = pin_conversation_url_fenced(
            &db,
            &pool,
            PinConversationInput {
                worker_label: "tab_1",
                task_id: &submitted.task.id,
                chatgpt_url: "https://chatgpt.com/c/stale",
                dispatch_attempt_id: Some(&first_attempt),
                authorized_worker: None,
            },
        )
        .await;
        assert!(matches!(stale, Err(AppError::OracleTaskNotFound(_))));
        db.drop().await.ok();
    }

    #[tokio::test]
    async fn followup_pins_to_owning_worker() {
        let Some(db) = connect_test_database("oracle_task_affinity").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 5;
        seed_pool(&db, &pool).await;

        // Open a session; tab_1 (account A) answers turn 1 and so becomes
        // the conversation owner.
        let t1 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(String::new()),
                ..prompt_input("turn one")
            },
        )
        .await
        .unwrap();
        let conv_id = t1.task.conversation_id.clone().expect("conv id minted");
        assert!(
            t1.task.required_worker_label.is_none(),
            "fresh task unpinned"
        );

        let claimed = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("claim turn one");
        assert_eq!(claimed.task_id, t1.task.id);
        worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &t1.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "turn one answer",
                images: vec![],
                files: vec![],
                chatgpt_url: Some("https://chatgpt.com/c/xyz"),
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();

        // Ownership is stamped on the session.
        let session = crate::services::oracle_session_service::get_session_for_consumer(
            &db, &owner, &conv_id,
        )
        .await
        .unwrap();
        assert_eq!(session.owner_worker_label.as_deref(), Some("tab_1"));

        // A follow-up copies the owner onto the task.
        let t2 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(conv_id.clone()),
                ..prompt_input("turn two")
            },
        )
        .await
        .unwrap();
        assert!(t2.task.is_followup);
        assert_eq!(t2.task.required_worker_label.as_deref(), Some("tab_1"));

        // A worker on a different account (tab_2) cannot claim the pinned
        // follow-up — it idles instead of misrouting.
        let other = claim_task(&db, &pool, "tab_2", None, None).await.unwrap();
        assert!(other.is_none(), "tab_2 must not claim tab_1's follow-up");

        // The owning account's worker claims it.
        let claimed2 = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("tab_1 claims its follow-up");
        assert_eq!(claimed2.task_id, t2.task.id);

        // A fresh single-shot task stays competitively load-balanced: any
        // worker, including tab_2, may claim it.
        let fresh = submit_task(&db, &pool, &submitter(&owner), prompt_input("fresh"))
            .await
            .unwrap();
        assert!(fresh.task.required_worker_label.is_none());
        let claimed_fresh = claim_task(&db, &pool, "tab_2", None, None)
            .await
            .unwrap()
            .expect("tab_2 claims a fresh task");
        assert_eq!(claimed_fresh.task_id, fresh.task.id);

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn stale_followup_affinity_is_released_after_grace() {
        let Some(db) = connect_test_database("oracle_task_affinity_grace").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 5;
        // task_timeout_secs is the affinity grace window (test_pool: 3600s).
        seed_pool(&db, &pool).await;

        // tab_1 (account A) owns the conversation.
        let t1 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(String::new()),
                ..prompt_input("turn one")
            },
        )
        .await
        .unwrap();
        let conv_id = t1.task.conversation_id.clone().unwrap();
        claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("claim turn one");
        worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &t1.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "turn one answer",
                images: vec![],
                files: vec![],
                chatgpt_url: Some("https://chatgpt.com/c/xyz"),
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();

        // A follow-up pins to tab_1, which has now vanished.
        let t2 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(conv_id.clone()),
                ..prompt_input("turn two")
            },
        )
        .await
        .unwrap();
        assert_eq!(t2.task.required_worker_label.as_deref(), Some("tab_1"));

        // Before the grace elapses, a different account still cannot claim it.
        assert!(
            claim_task(&db, &pool, "tab_2", None, None)
                .await
                .unwrap()
                .is_none(),
            "pinned follow-up must not be claimable before grace"
        );

        // Age the follow-up past the grace window (simulates tab_1 never
        // returning).
        db.collection::<OracleTask>(ORACLE_TASKS)
            .update_one(
                doc! { "_id": &t2.task.id },
                doc! { "$set": { "created_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(pool.task_timeout_secs as i64 + 60)) } },
            )
            .await
            .unwrap();

        // Now any worker may claim it (affinity released), freeing the quota.
        let recovered = claim_task(&db, &pool, "tab_2", None, None)
            .await
            .unwrap()
            .expect("released follow-up claimable by any worker");
        assert_eq!(recovered.task_id, t2.task.id);
        let (claimed_doc, _) = get_task_for_consumer(&db, &owner, &t2.task.id)
            .await
            .unwrap();
        assert!(claimed_doc.required_worker_label.is_none());
        assert_eq!(claimed_doc.assigned_worker_id.as_deref(), Some("tab_2"));

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn failed_first_turn_leaves_session_unowned() {
        let Some(db) = connect_test_database("oracle_task_failed_first_turn").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 5;
        seed_pool(&db, &pool).await;

        let t1 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(String::new()),
                ..prompt_input("turn one")
            },
        )
        .await
        .unwrap();
        let conv_id = t1.task.conversation_id.clone().unwrap();
        claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("claim turn one");

        // Turn 1 fails even though a chat URL was reported.
        let outcome = worker_submit_result(
            &db,
            &pool,
            "tab_1",
            &t1.task.id,
            WorkerResultInput {
                failure_detail: None,
                observed_model_switcher: None,
                observed_model_effort: None,
                authorized_worker: None,
                response: "ERROR: extraction failed",
                images: vec![],
                files: vec![],
                chatgpt_url: Some("https://chatgpt.com/c/xyz"),
                model: None,
                script_version: None,
                retention_days: 30,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ResultOutcome::Failed);

        // The turn is counted and the URL pinned, but ownership is NOT
        // stamped on a failed first turn.
        let session = crate::services::oracle_session_service::get_session_for_consumer(
            &db, &owner, &conv_id,
        )
        .await
        .unwrap();
        assert_eq!(session.turn_count, 1);
        assert!(session.owner_worker_label.is_none());

        // So the next follow-up stays unpinned (any worker may serve it).
        let t2 = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                conversation_id: Some(conv_id.clone()),
                ..prompt_input("turn two")
            },
        )
        .await
        .unwrap();
        assert!(t2.task.is_followup);
        assert!(t2.task.required_worker_label.is_none());

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn attach_conversation_imports_transcript_turns() {
        let Some(db) = connect_test_database("oracle_task_attach").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 5;
        seed_pool(&db, &pool).await;

        let invalid = attach_conversation(
            &db,
            &pool,
            &submitter(&owner),
            "https://example.com/c/nope",
            None,
        )
        .await;
        assert!(matches!(invalid, Err(AppError::ValidationError(_))));

        let (session, scrape_task) = attach_conversation(
            &db,
            &pool,
            &submitter(&owner),
            "https://chatgpt.com/c/abc",
            Some("import".to_string()),
        )
        .await
        .unwrap();
        assert_eq!(session.origin, "imported");
        assert_eq!(
            session.chatgpt_url.as_deref(),
            Some("https://chatgpt.com/c/abc")
        );
        assert_eq!(scrape_task.kind, "scrape");
        assert_eq!(
            scrape_task.conversation_id.as_deref(),
            Some(session.id.as_str())
        );

        let claimed = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("scrape task");
        assert_eq!(claimed.kind, "scrape");
        assert_eq!(
            claimed.conversation_url.as_deref(),
            Some("https://chatgpt.com/c/abc")
        );

        let stale = worker_submit_transcript_fenced(
            &db,
            &pool,
            "tab_1",
            &scrape_task.id,
            WorkerTranscriptInput {
                authorized_worker: None,
                turns: &[],
                chatgpt_url: Some("https://chatgpt.com/c/abc"),
                retention_days: 30,
                dispatch_attempt_id: Some("stale-attempt"),
            },
        )
        .await
        .unwrap();
        assert_eq!(stale, TranscriptOutcome::Ignored);

        let outcome = worker_submit_transcript_fenced(
            &db,
            &pool,
            "tab_1",
            &scrape_task.id,
            WorkerTranscriptInput {
                authorized_worker: None,
                turns: &[
                    TranscriptTurn {
                        role: "assistant".to_string(),
                        text: "ignored intro".to_string(),
                    },
                    TranscriptTurn {
                        role: "user".to_string(),
                        text: "first question".to_string(),
                    },
                    TranscriptTurn {
                        role: "assistant".to_string(),
                        text: "first answer".to_string(),
                    },
                    TranscriptTurn {
                        role: "user".to_string(),
                        text: "second question".to_string(),
                    },
                    TranscriptTurn {
                        role: "assistant".to_string(),
                        text: "second answer".to_string(),
                    },
                    TranscriptTurn {
                        role: "user".to_string(),
                        text: "trailing".to_string(),
                    },
                ],
                chatgpt_url: Some("https://chatgpt.com/c/abc"),
                retention_days: 30,
                dispatch_attempt_id: claimed.dispatch_attempt_id.as_deref(),
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, TranscriptOutcome::Imported { pairs: 2 });

        let (_, tasks) =
            crate::services::oracle_session_service::list_session_tasks(&db, &owner, &session.id)
                .await
                .unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].kind, "prompt");
        assert_eq!(tasks[0].prompt, "first question");
        assert_eq!(tasks[0].response.as_deref(), Some("first answer"));
        assert_eq!(tasks[1].prompt, "second question");
        assert_eq!(tasks[1].response.as_deref(), Some("second answer"));

        let imported_session = crate::services::oracle_session_service::get_session_for_consumer(
            &db,
            &owner,
            &session.id,
        )
        .await
        .unwrap();
        assert_eq!(imported_session.turn_count, 2);

        let late = worker_submit_transcript(&db, &pool, "tab_1", &scrape_task.id, &[], None, 30)
            .await
            .unwrap();
        assert_eq!(late, TranscriptOutcome::Ignored);

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn extract_url_mints_task_and_enforces_quotas() {
        let Some(db) = connect_test_database("oracle_task_extract").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        seed_person(&db, &other).await;
        let mut pool = test_pool(&owner);
        pool.max_queue_length = 2;
        pool.per_user_max_inflight = 1;
        pool.allow_extract = true;
        seed_pool(&db, &pool).await;

        let task = extract_url(
            &db,
            &pool,
            &submitter(&owner),
            "https://example.com/articles/alpha?tracking=1",
            Some("reader".to_string()),
        )
        .await
        .unwrap();
        assert_eq!(task.kind, "extract");
        assert_eq!(
            task.target_url.as_deref(),
            Some("https://example.com/articles/alpha?tracking=1")
        );
        assert_eq!(task.prompt, "[extract url]");
        assert_eq!(task.conversation_id, None);
        assert!(!task.is_followup);
        assert_eq!(task.model_label.as_deref(), Some("reader"));

        let claimed = claim_task(&db, &pool, "tab_1", None, None)
            .await
            .unwrap()
            .expect("extract task");
        assert_eq!(claimed.kind, "extract");
        assert_eq!(claimed.task_id, task.id);
        assert_eq!(
            claimed.target_url.as_deref(),
            Some("https://example.com/articles/alpha?tracking=1")
        );

        let per_user_block = extract_url(
            &db,
            &pool,
            &submitter(&owner),
            "https://example.com/articles/beta",
            None,
        )
        .await;
        assert!(matches!(
            per_user_block,
            Err(AppError::OracleQuotaExceeded(_))
        ));

        let other_task = extract_url(
            &db,
            &pool,
            &submitter(&other),
            "https://example.org/queued",
            None,
        )
        .await
        .unwrap();
        assert_eq!(other_task.model_label.as_deref(), Some("chatgpt-6-pro"));

        let extra = uuid::Uuid::new_v4().to_string();
        seed_person(&db, &extra).await;
        extract_url(
            &db,
            &pool,
            &submitter(&extra),
            "https://example.org/also-queued",
            None,
        )
        .await
        .unwrap();

        let queue_full_actor = uuid::Uuid::new_v4().to_string();
        seed_person(&db, &queue_full_actor).await;
        let queue_full = extract_url(
            &db,
            &pool,
            &submitter(&queue_full_actor),
            "https://example.net/full",
            None,
        )
        .await;
        assert!(matches!(queue_full, Err(AppError::OracleQueueFull(_))));

        let invalid = extract_url(&db, &pool, &submitter(&owner), "ftp://example.com/", None).await;
        assert!(matches!(invalid, Err(AppError::ValidationError(_))));

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn extract_url_rejects_when_pool_disallows() {
        let Some(db) = connect_test_database("oracle_task_extract_disabled").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;

        let result = extract_url(
            &db,
            &pool,
            &submitter(&owner),
            "https://example.com/article",
            None,
        )
        .await;
        assert!(matches!(result, Err(AppError::OracleExtractDisabled(_))));

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn cancel_and_idempotent_client_ref() {
        let Some(db) = connect_test_database("oracle_task_cancel").await else {
            return;
        };
        // The partial unique index lives in db::ensure_indexes; create the
        // equivalent here so the dedup path is exercised.
        db.collection::<Document>(ORACLE_TASKS)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! { "pool_id": 1, "submitter_user_id": 1, "client_ref": 1 })
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! { "client_ref": { "$exists": true } })
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();

        let owner = uuid::Uuid::new_v4().to_string();
        let stranger = uuid::Uuid::new_v4().to_string();
        seed_person(&db, &stranger).await;
        let mut pool = test_pool(&owner);
        pool.per_user_max_inflight = 5;
        seed_pool(&db, &pool).await;
        let mut other_pool = test_pool(&owner);
        other_pool.per_user_max_inflight = 5;
        seed_pool(&db, &other_pool).await;

        let submitted = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                client_ref: Some("retry-key-1".to_string()),
                ..prompt_input("idempotent")
            },
        )
        .await
        .unwrap();
        assert!(!submitted.deduplicated);

        // Blind retry with the same client_ref returns the same task.
        let retried = submit_task(
            &db,
            &pool,
            &submitter(&owner),
            SubmitTaskInput {
                client_ref: Some("retry-key-1".to_string()),
                ..prompt_input("idempotent retry")
            },
        )
        .await
        .unwrap();
        assert!(retried.deduplicated);
        assert_eq!(retried.task.id, submitted.task.id);

        let other_pool_submit = submit_task(
            &db,
            &other_pool,
            &submitter(&owner),
            SubmitTaskInput {
                client_ref: Some("retry-key-1".to_string()),
                ..prompt_input("same ref, different pool")
            },
        )
        .await
        .unwrap();
        assert!(!other_pool_submit.deduplicated);
        assert_ne!(other_pool_submit.task.id, submitted.task.id);

        // Strangers cannot read or cancel someone else's task.
        let read = get_task_for_consumer(&db, &stranger, &submitted.task.id).await;
        assert!(matches!(read, Err(AppError::OracleTaskNotFound(_))));
        let cancel = cancel_task(&db, &stranger, &submitted.task.id, 30).await;
        assert!(matches!(cancel, Err(AppError::OracleTaskNotFound(_))));

        // Owner cancels; repeat cancel is idempotent.
        let cancelled = cancel_task(&db, &owner, &submitted.task.id, 30)
            .await
            .unwrap();
        assert_eq!(cancelled.status, OracleTaskStatus::Cancelled);
        let again = cancel_task(&db, &owner, &submitted.task.id, 30)
            .await
            .unwrap();
        assert_eq!(again.status, OracleTaskStatus::Cancelled);

        // A worker that somehow claims it later acks into Cancelled.
        let ack = worker_ack(
            &db,
            &pool,
            "tab_1",
            &submitted.task.id,
            WorkerAckInput {
                authorized_worker: None,
                phase: None,
                phase_detail: None,
                script_version: None,
                page_url: None,
                dispatch_attempt_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(ack, AckOutcome::Cancelled);

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn queue_cap_and_pool_status() {
        let Some(db) = connect_test_database("oracle_task_status").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let mut pool = test_pool(&owner);
        pool.max_queue_length = 2;
        pool.per_user_max_inflight = 10;
        seed_pool(&db, &pool).await;

        submit_task(&db, &pool, &submitter(&owner), prompt_input("a"))
            .await
            .unwrap();
        submit_task(&db, &pool, &submitter(&owner), prompt_input("b"))
            .await
            .unwrap();
        let overflow = submit_task(&db, &pool, &submitter(&owner), prompt_input("c")).await;
        assert!(matches!(overflow, Err(AppError::OracleQueueFull(_))));

        // No workers yet: diagnosis flags the waiting queue.
        let status = pool_status(&db, &pool).await.unwrap();
        assert_eq!(status.queued, 2);
        assert_eq!(status.dispatched, 0);
        assert_eq!(status.diagnosis, "queue_waiting_for_worker");
        assert!(status.active_workers.is_empty());

        // A worker claims: status shows it.
        claim_task(&db, &pool, "tab_1", Some("v1"), Some("chatgpt.com"))
            .await
            .unwrap()
            .expect("claim");
        let status = pool_status(&db, &pool).await.unwrap();
        assert_eq!(status.queued, 1);
        assert_eq!(status.dispatched, 1);
        assert_eq!(status.diagnosis, "running");
        assert_eq!(status.active_workers.len(), 1);
        assert_eq!(status.active_workers[0].worker_label, "tab_1");
        assert_eq!(
            status.active_workers[0].script_version.as_deref(),
            Some("v1")
        );

        db.drop().await.ok();
    }

    #[tokio::test]
    async fn oracle_lazy_task_maintenance_bounds_writes_without_starving_unroutables() {
        let db =
            crate::test_utils::connect_transaction_test_database("oracle_task_maintenance_batches")
                .await;
        let owner = uuid::Uuid::new_v4().to_string();
        let pool = test_pool(&owner);
        seed_pool(&db, &pool).await;
        let tasks = db.collection::<Document>(ORACLE_TASKS);
        let past = bson::DateTime::from_chrono(Utc::now() - Duration::days(1));
        let count = TASK_MAINTENANCE_BATCH_SIZE as usize + 3;
        tasks.insert_many((0..count).map(|i|doc! {
            "_id":format!("affinity-{i:03}"),"pool_id":&pool.id,"status":"queued","required_worker_label":"gone","created_at":past,
        })).await.unwrap();
        // Status recovery owns the normal pool transaction; use an explicit
        // transaction here to observe exactly one maintenance invocation.
        for expected in [TASK_MAINTENANCE_BATCH_SIZE as u64, 3] {
            let mut session = db.client().start_session().await.unwrap();
            session.start_transaction().await.unwrap();
            crate::services::oracle_mutation_service::lock_expected_pool(
                &db,
                &mut session,
                &pool,
                false,
            )
            .await
            .unwrap();
            assert_eq!(
                release_stale_affinity_in_session(&db, &mut session, &pool)
                    .await
                    .unwrap(),
                expected
            );
            session.commit_transaction().await.unwrap();
        }
        assert_eq!(
            tasks
                .count_documents(doc! {"required_worker_label":{"$ne":null}})
                .await
                .unwrap(),
            0
        );
        // A whole leading batch is still routable. The scan must pass those
        // rows and cap actual failed writes rather than scanned candidates.
        db.collection::<Document>(ORACLE_WORKERS).insert_one(doc! {
            "_id":worker_doc_id(&pool.id,"alternate"),"pool_id":&pool.id,"worker_label":"alternate","last_seen_at":bson::DateTime::now(),
        }).await.unwrap();
        let mut rows: Vec<_> = (0..count).map(|i|doc! {
            "_id":format!("a-routable-{i:03}"),"pool_id":&pool.id,"status":"queued","reroute_count":1,
            "failure_reason":"usage_limit_reached","excluded_worker_ids":["other"],"created_at":past,
        }).collect();
        rows.extend((0..count).map(|i|doc! {
            "_id":format!("z-unroutable-{i:03}"),"pool_id":&pool.id,"status":"queued","reroute_count":1,
            "failure_reason":"usage_limit_reached","excluded_worker_ids":["alternate"],"created_at":past,
        }));
        // These compact rows intentionally omit prompt/result fields: the
        // settlement projection must deserialize only routing/failure metadata.
        tasks.insert_many(rows).await.unwrap();
        settle_unroutable_capacity_tasks(&db, &pool.id, 30)
            .await
            .unwrap();
        assert_eq!(
            tasks
                .count_documents(doc! {"status":"failed"})
                .await
                .unwrap(),
            TASK_MAINTENANCE_BATCH_SIZE as u64
        );
        settle_unroutable_capacity_tasks(&db, &pool.id, 30)
            .await
            .unwrap();
        assert_eq!(
            tasks
                .count_documents(doc! {"status":"failed"})
                .await
                .unwrap(),
            count as u64
        );
        assert_eq!(
            tasks
                .count_documents(doc! {"_id":{"$regex":"^a-routable"},"status":"queued"})
                .await
                .unwrap(),
            count as u64
        );
        db.drop().await.unwrap();
    }
}

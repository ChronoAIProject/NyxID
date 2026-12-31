//! NyxBot Notifications: the durable per-person feed behind the bell.
//!
//! Workspace asks are discovered remotely and revalidated at read time.
//! Local producers write inside the source transition's own MongoDB transaction
//! (turn settlement, trigger terminal, pause notice, card creation and
//! decision, web-group replies, collaboration posts), so a row exists if and
//! only if its source transition committed. Every producer first proves its
//! parent is live by writing it (or by relying on a write the transaction
//! already makes), which serializes it against a concurrent delete, unlink,
//! chat removal or destroy: snapshot reads alone would allow write skew. The
//! erasure fence of each source transaction covers these writes.
//!
//! Rows carry identifiers, kind, counts, timestamps, read/resolved state and
//! push state only. Previews are computed at list time from the referenced
//! source after live ownership checks; rows whose source is gone are purged.
use crate::services::job_health::mongo::DbJob;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Mutex, OnceLock},
    time::Instant,
};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use futures::{FutureExt, StreamExt, TryStreamExt};
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{self, Document, doc},
    options::{IndexOptions, ReturnDocument},
};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_agent::COLLECTION_NAME as AGENTS,
        assistant_conversation::{
            ActiveTurn, AssistantConversation, COLLECTION_NAME as CONVERSATIONS, PlatformThread,
            TurnOrigin,
        },
        assistant_group::{
            AssistantGroup, COLLECTION_NAME as GROUPS, GroupMessage,
            MESSAGES_COLLECTION_NAME as GROUP_MESSAGES,
        },
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
        assistant_notification::{
            AssistantNotification, COLLECTION_NAME, NotificationKind, NotificationSource,
            PushState, SourceType,
        },
        assistant_settings::NotificationPushPreferences,
        guest_approval_refusal::COLLECTION_NAME as GUEST_NOTIFICATIONS,
        nyxbot_channel::{COLLECTION_NAME as CHANNELS, THREADS_COLLECTION_NAME as CHANNEL_THREADS},
        org_channel::MESSAGES as ORG_CHANNEL_MESSAGES,
        org_membership::COLLECTION_NAME as ORG_MEMBERSHIPS,
        platform_personal_binding::COLLECTION_NAME as PLATFORM_BINDINGS,
        trigger::COLLECTION_NAME as TRIGGERS,
        trigger_run::{COLLECTION_NAME as RUNS, RunOutcome, TriggerRun},
        trigger_schedule::DeliverTo,
        user::COLLECTION_NAME as USERS,
    },
    services::{
        api_key_mutation_service as transactions,
        assistant_links::{AGENT_DETAILS_CHANNELS, AssistantPage},
        assistant_nyxagent::TurnError,
        feature_flag_service,
        notification_service::automation,
    },
};

pub const FLAG_KEY: &str = "assistant:notifications";
/// Durable per-person rolling push budget (`_id` = user id).
pub const PUSH_BUDGETS: &str = "assistant_notification_push_budgets";
/// Durable per-source push slots (`_id` = person + visible source,
/// `user_id` for erasure), TTL one hour.
pub const PUSH_SOURCES: &str = "assistant_notification_push_sources";
/// Channel statuses whose feed is visible. Failed and disconnected channels
/// hide their rows until repaired; actual retirement purges the rows.
pub const LIVE_CHANNEL_STATUSES: [&str; 2] = ["pending", "active"];
pub const LANE_ORG_GUEST: &str = "org_guest";
pub const LANE_ORG_MEMBER: &str = "org_member";
/// Rows expire this long after their last activity.
pub const RETENTION_DAYS: i64 = 30;
pub const MAX_LIST_LIMIT: usize = 50;
pub const DEFAULT_LIST_LIMIT: usize = 20;
pub const MAX_READ_IDS: usize = 100;
/// Single-line preview length in Unicode scalars.
pub const PREVIEW_CHARS: usize = 200;
/// Bounded per-source aggregate on the summary.
pub const SUMMARY_SOURCES: usize = 200;
/// Activity candidates across both feeds. Pending decisions are independent.
const SUMMARY_ACTIVITY: i64 = 1_000;
/// Per-process flag cache: admin flips apply within this window.
const FLAG_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const FLAG_CACHE_CAPACITY: usize = 4096;
const PUSH_PREFERENCE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const PUSH_PREFERENCE_CACHE_CAPACITY: usize = 4096;
/// Push: at most one push per visible source in this window and this many
/// per rolling hour.
pub const PUSH_SOURCE_INTERVAL_MINUTES: i64 = 10;
pub const PUSH_HOURLY_LIMIT: usize = 30;
/// A `sending` claim older than this is ambiguous: it becomes `unknown`
/// and is never resent.
const PUSH_SENDING_STALE_MINUTES: i64 = 10;
/// Conclusive retryable refusals (429/503) retry at least this far apart, at
/// most this many attempts, within this window after the first attempt.
pub const PUSH_MAX_ATTEMPTS: u32 = 3;
pub const PUSH_RETRY_MIN_SECONDS: i64 = 60;
/// A row that coalesced between batched preparation and its claim gives the
/// claim back while it is younger than this, so the next sweep pushes the
/// newer preview; older rows are pushed with the prepared preview so a
/// continually coalescing source cannot starve its push.
pub const PUSH_REQUEUE_GRACE_MINUTES: i64 = 2;
pub const PUSH_RETRY_WINDOW_MINUTES: i64 = 30;
const PUSH_BATCH: i64 = 64;
const PUSH_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const PUSH_CONCURRENCY: usize = 4;
const PUSH_SWEEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const PUSH_WORKER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const PUSH_WORKER_LEASE_SECONDS: i64 = 45;
pub(super) const PUSH_WORKER_STATE: &str = "assistant_notification_worker";
/// Skipped run reasons the owner can act on (D3), taken from the scheduler's
/// real terminal reasons: `grace_expired` is what a run deferred by budget,
/// capacity or a busy thread settles as when its window closes. Other skips
/// (`overlap*`, `trigger_paused`, `trigger_deleted`, `missed_window`) are
/// expected or owner-caused and produce nothing.
const ACTIONABLE_SKIP_REASONS: &[&str] = &[
    "grace_expired",
    "queue_full",
    "owner_unavailable",
    "target_unavailable",
    "assistant_disabled",
];

/// Stored field names for purge and resolution filters.
pub mod fields {
    pub const USER_ID: &str = "user_id";
    pub const KIND: &str = "kind";
    pub const SOURCE_TYPE: &str = "source.type";
    pub const SOURCE_ID: &str = "source.id";
    pub const SOURCE_CONVERSATION_ID: &str = "source.conversation_id";
    pub const SOURCE_GROUP_ID: &str = "source.group_id";
    pub const SOURCE_CHANNEL_ID: &str = "source.channel_id";
    pub const SOURCE_THREAD_ID: &str = "source.thread_id";
    pub const SOURCE_TRIGGER_ID: &str = "source.trigger_id";
    pub const SOURCE_AGENT_ID: &str = "source.agent_id";
    pub const SOURCE_RUN_ID: &str = "source.run_id";
    pub const SOURCE_CARD_ID: &str = "source.card_id";
    pub const SOURCE_API_KEY_ID: &str = "source.api_key_id";
    /// Linked platform chats: unlink purges every row of the binding.
    pub const SOURCE_PLATFORM_BINDING_ID: &str = "source.platform_binding_id";
}

// ---------------------------------------------------------------------------
// Feature flag
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct AdmissionFeatures {
    notifications: bool,
    turn_handoff: bool,
}

type FlagCache = Mutex<HashMap<String, (Instant, AdmissionFeatures)>>;

fn flag_cache() -> &'static FlagCache {
    static CACHE: OnceLock<FlagCache> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn flag_cache_key(db: &Database, user_id: &str) -> String {
    // Isolated test databases and tenants model independent deployments in
    // one process: never share a person's flag across databases.
    format!("{}\u{1f}{user_id}", db.name())
}

/// Whether the feed is enabled for `user_id`, with a bounded per-process
/// cache so producers without an admission snapshot add no database reads
/// on hot paths. Admin flag changes apply within [`FLAG_CACHE_TTL`].
pub async fn enabled(db: &Database, user_id: &str) -> AppResult<bool> {
    if let Some(features) = cached_features(db, user_id) {
        return Ok(features.notifications);
    }
    let features = feature_flag_service::resolve_personal_features(db, user_id).await?;
    cache_features(db, user_id, &features);
    Ok(enabled_in(&features))
}

pub(crate) fn turn_handoff_enabled(db: &Database, user_id: &str) -> bool {
    cached_features(db, user_id).is_some_and(|features| features.turn_handoff)
}

pub(crate) fn has_admission_features(db: &Database, user_id: &str) -> bool {
    cached_features(db, user_id).is_some()
}

fn cached_features(db: &Database, user_id: &str) -> Option<AdmissionFeatures> {
    let key = flag_cache_key(db, user_id);
    flag_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .filter(|(at, _)| at.elapsed() < FLAG_CACHE_TTL)
        .map(|(_, value)| *value)
}

/// The same decision from an already-resolved feature snapshot (HTTP
/// handlers reuse the engine's `require_enabled_features` result).
pub fn enabled_in(features: &[String]) -> bool {
    features.iter().any(|key| key == FLAG_KEY)
}

/// Seed the cache from a feature snapshot the caller already resolved for
/// `user_id` (the engine gate), so the admission that follows reads nothing
/// and agrees with the gate even when an older cached decision differs.
pub fn cache_features(db: &Database, user_id: &str, features: &[String]) {
    let key = flag_cache_key(db, user_id);
    let mut cache = flag_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= FLAG_CACHE_CAPACITY && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(
        key,
        (
            Instant::now(),
            AdmissionFeatures {
                notifications: enabled_in(features),
                turn_handoff: features
                    .iter()
                    .any(|key| key == feature_flag_service::TURN_HANDOFF_FLAG_KEY),
            },
        ),
    );
}

/// Forget this database's cached decisions (tests flip the flag mid-run;
/// each test owns a database, so parallel tests never evict each other).
#[cfg(test)]
pub fn reset_flag_cache(db: &Database) {
    let prefix = format!("{}\u{1f}", db.name());
    flag_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|key, _| !key.starts_with(&prefix));
}

// The producer cache contains preferences only, never ACLs or content. Settings
// writes seed the local entry immediately; other replicas converge within 30s.
type PushPreferenceCache = HashMap<String, (Instant, NotificationPushPreferences)>;
fn push_preference_cache() -> &'static Mutex<PushPreferenceCache> {
    static CACHE: OnceLock<Mutex<PushPreferenceCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub fn cache_push_preferences(db: &Database, user_id: &str, value: NotificationPushPreferences) {
    let key = flag_cache_key(db, user_id);
    let mut cache = push_preference_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if cache.len() >= PUSH_PREFERENCE_CACHE_CAPACITY && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(key, (Instant::now(), value));
}

async fn creation_push_plan(
    db: &Database,
    user_id: &str,
    kind: NotificationKind,
) -> AppResult<PushPlan> {
    let key = flag_cache_key(db, user_id);
    let started = Instant::now();
    let cached = push_preference_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key)
        .filter(|(at, _)| at.elapsed() < PUSH_PREFERENCE_CACHE_TTL)
        .map(|(_, value)| *value);
    let value = match cached {
        Some(value) => value,
        None => {
            let loaded = crate::services::assistant_settings_service::get(db, user_id)
                .await?
                .notifications
                .push;
            let mut cache = push_preference_cache()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            // Do not overwrite a settings PUT that completed while this read was in flight.
            if let Some((_, value)) = cache.get(&key).filter(|(at, _)| *at >= started) {
                *value
            } else {
                if cache.len() >= PUSH_PREFERENCE_CACHE_CAPACITY && !cache.contains_key(&key) {
                    cache.clear();
                }
                cache.insert(key, (Instant::now(), loaded));
                loaded
            }
        }
    };
    Ok(if push_preferred(&value, kind) {
        PushPlan::Pending
    } else {
        PushPlan::Skipped("preference_off")
    })
}

// ---------------------------------------------------------------------------
// Indexes
// ---------------------------------------------------------------------------

fn feed_collection(source: &NotificationSource) -> &'static str {
    if source.source_type == SourceType::WorkspaceAsk {
        super::assistant_service_execution::COLLECTION
    } else if source.source_type == SourceType::AgentGrants {
        GUEST_NOTIFICATIONS
    } else {
        COLLECTION_NAME
    }
}

pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    super::guild::notices::ensure_indexes(db).await?;
    for collection_name in [COLLECTION_NAME, GUEST_NOTIFICATIONS] {
        ensure_feed_indexes(db, collection_name).await?;
    }
    db.collection::<Document>(PUSH_SOURCES)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"sent_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(3600))
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(PUSH_SOURCES)
        .create_index(IndexModel::builder().keys(doc! {"user_id": 1}).build())
        .await?;
    ensure_worker_state(db, "push").await?;
    Ok(())
}

async fn ensure_feed_indexes(db: &Database, collection_name: &str) -> mongodb::error::Result<()> {
    let collection = db.collection::<Document>(collection_name);
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id": 1, "updated_at": -1, "_id": -1})
                .build(),
        )
        .await?;
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id": 1, "unread": 1, "resolved_at": 1, "kind": 1})
                .build(),
        )
        .await?;
    // Coalescing: at most one unread row per person and source.
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id": 1, "source_key": 1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"coalesced": true, "unread": true})
                        .build(),
                )
                .build(),
        )
        .await?;
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! {"kind": 1, "resolved_at": 1, "card_expires_at": 1})
                .build(),
        )
        .await?;
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! {"push.state": 1, "created_at": 1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"push.state": {"$in": ["pending", "sending", "retrying"]}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    for field in [
        fields::SOURCE_CONVERSATION_ID,
        fields::SOURCE_GROUP_ID,
        fields::SOURCE_CHANNEL_ID,
        fields::SOURCE_THREAD_ID,
        fields::SOURCE_TRIGGER_ID,
        fields::SOURCE_AGENT_ID,
        fields::SOURCE_RUN_ID,
        fields::SOURCE_CARD_ID,
        fields::SOURCE_API_KEY_ID,
        fields::SOURCE_PLATFORM_BINDING_ID,
    ] {
        collection
            .create_index(
                IndexModel::builder()
                    .keys(doc! {field: 1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(doc! {field: {"$type": "string"}})
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Producers
// ---------------------------------------------------------------------------

fn bson_date(at: DateTime<Utc>) -> bson::DateTime {
    bson::DateTime::from_chrono(at)
}

fn deterministic_id(scope: &str, id: &str) -> String {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("nyxid:notification:{scope}:{id}").as_bytes(),
    )
    .to_string()
}

/// Coalescing follows the visible destination (D5): channel and background
/// activity on one saved conversation share a key; public organization chats
/// and groups retain their own destination identity. The row keeps the latest kind.
pub fn source_key(source: &NotificationSource) -> String {
    let destination_type = if source.source_type == SourceType::ChannelChat
        && source.conversation_id.as_deref() == Some(source.id.as_str())
    {
        SourceType::Conversation
    } else {
        source.source_type
    };
    format!("{}:{}", destination_type.as_str(), source.id)
}

enum PushPlan {
    Pending,
    Skipped(&'static str),
}

struct NewRow<'a> {
    user_id: &'a str,
    kind: NotificationKind,
    source: NotificationSource,
    /// Deterministic identity for one-per-run/card rows.
    id: Option<String>,
    outcome: Option<String>,
    reason: Option<String>,
    card_expires_at: Option<DateTime<Utc>>,
    push: PushPlan,
}

/// The push barrier at creation. `kind` freezes the creating kind: a later
/// coalesce may relabel the row, but the person is pushed for what they
/// opted into, and the payload is built for that kind.
fn push_state(plan: &PushPlan, kind: NotificationKind) -> PushState {
    let (state, code) = match plan {
        PushPlan::Pending => ("pending", None),
        PushPlan::Skipped(code) => ("skipped", Some((*code).to_owned())),
    };
    PushState {
        state: state.into(),
        kind: Some(kind),
        attempt: None,
        code,
        attempts: 0,
        claimed_at: None,
        first_attempt_at: None,
        retry_at: None,
        sent_at: None,
    }
}

fn notification_row(new: NewRow<'_>) -> AssistantNotification {
    let now = Utc::now();
    let mut expires_at = now + Duration::days(RETENTION_DAYS);
    if let Some(card_expires_at) = new.card_expires_at {
        // A pending decision never expires before its card does.
        expires_at = expires_at.max(card_expires_at);
    }
    let key = source_key(&new.source);
    let coalesced = new.kind.coalesced();
    AssistantNotification {
        id: new.id.unwrap_or_else(|| Uuid::new_v4().to_string()),
        user_id: new.user_id.to_owned(),
        kind: new.kind,
        source: new.source,
        source_key: key,
        coalesced,
        unread: true,
        read_at: None,
        resolved_at: None,
        resolution: None,
        card_expires_at: new.card_expires_at,
        count: 1,
        outcome: new.outcome,
        reason: new.reason,
        push: Some(push_state(&new.push, new.kind)),
        created_at: now,
        updated_at: now,
        expires_at,
    }
}

fn notification_document(row: &AssistantNotification) -> AppResult<Document> {
    bson::to_document(row)
        .map_err(|_| AppError::Internal("Notification serialization failed".into()))
}

/// Record one row with exactly one row write inside the caller's
/// transaction. Coalesced kinds upsert on the unique partial index
/// (person, visible source, unread): a concurrent producer conflicts
/// transiently and retries, never duplicates. Deterministic rows are an
/// insert-if-absent upsert, so retries and recovery never duplicate.
async fn record_in_session(
    db: &Database,
    session: &mut ClientSession,
    mut new: NewRow<'_>,
) -> AppResult<()> {
    if matches!(new.push, PushPlan::Pending) {
        new.push = creation_push_plan(db, new.user_id, new.kind).await?;
    }
    let row = notification_row(new);
    let mut document = notification_document(&row)?;
    let collection = db.collection::<Document>(feed_collection(&row.source));
    if !row.coalesced {
        collection
            .update_one(doc! {"_id": &row.id}, doc! {"$setOnInsert": document})
            .upsert(true)
            .session(&mut *session)
            .await?;
        return Ok(());
    }
    // Latest-event fields move onto an existing unread row; everything else
    // is fixed at insert. The filter's equality fields seed the new row.
    let mut set = doc! {};
    let mut on_insert = doc! {};
    let source = document
        .remove("source")
        .and_then(|value| value.as_document().cloned())
        .unwrap_or_default();
    // Every source field follows the latest activity, including clearing stale
    // channel references after a background event on the same visible thread.
    set.insert("source", source);
    for (field, value) in document {
        match field.as_str() {
            "user_id" | "source_key" | "coalesced" | "unread" | "count" => {}
            "kind" | "outcome" | "reason" | "updated_at" | "expires_at" => {
                set.insert(field, value);
            }
            _ => {
                on_insert.insert(field, value);
            }
        }
    }
    collection
        .update_one(
            doc! {"user_id": &row.user_id, "source_key": &row.source_key, "coalesced": true, "unread": true},
            doc! {"$setOnInsert": on_insert, "$set": set, "$inc": {"count": 1_i64}},
        )
        .upsert(true)
        .session(&mut *session)
        .await?;
    Ok(())
}

pub(super) fn ask_document(
    user: &str,
    id: String,
    source: NotificationSource,
    preferences: &NotificationPushPreferences,
) -> AppResult<Document> {
    let kind = NotificationKind::NeedsDecision;
    notification_document(&notification_row(NewRow {
        user_id: user,
        id: Some(id),
        kind,
        reason: Some("workspace_ask".into()),
        outcome: None,
        source,
        card_expires_at: None,
        push: if push_preferred(preferences, kind) {
            PushPlan::Pending
        } else {
            PushPlan::Skipped("preference_off")
        },
    }))
}

pub(crate) async fn record_workspace_limit(
    db: &Database,
    session: &mut ClientSession,
    thread: &AssistantConversation,
    message: &str,
    turn: &str,
) -> AppResult<()> {
    record_in_session(
        db,
        session,
        NewRow {
            user_id: &thread.user_id,
            kind: NotificationKind::AgentUpdate,
            source: NotificationSource {
                source_type: SourceType::Conversation,
                id: thread.id.clone(),
                conversation_id: Some(thread.id.clone()),
                agent_id: thread.agent_id.clone(),
                message_id: Some(message.into()),
                turn_id: Some(turn.into()),
                ..Default::default()
            },
            id: None,
            outcome: None,
            reason: Some("workspace_limit".into()),
            card_expires_at: None,
            push: PushPlan::Pending,
        },
    )
    .await
}

pub(crate) async fn record_guest_refusal(
    db: &Database,
    session: &mut ClientSession,
    recipient: &str,
    agent: &str,
    service: &str,
) -> AppResult<()> {
    record_in_session(
        db,
        session,
        NewRow {
            user_id: recipient,
            kind: NotificationKind::AgentUpdate,
            source: NotificationSource {
                source_type: SourceType::AgentGrants,
                id: deterministic_id(agent, service),
                agent_id: Some(agent.into()),
                refusal_service_id: Some(service.into()),
                ..Default::default()
            },
            id: None,
            outcome: None,
            reason: Some(super::guest_approval_refusal_service::REASON.into()),
            card_expires_at: None,
            push: PushPlan::Pending,
        },
    )
    .await
}

/// The run is the write fence. Trigger deletion writes every non-terminal run in
/// its transaction before purging feed rows, so a late terminal cannot survive
/// deletion; unrelated runs never write the trigger merely for notifications.
async fn fence_run(
    db: &Database,
    session: &mut ClientSession,
    run: &TriggerRun,
) -> AppResult<bool> {
    let exists = db
        .collection::<Document>(RUNS)
        .update_one(
            doc! {"_id": &run.id, "user_id": &run.user_id, "trigger_id": &run.trigger_id},
            doc! {"$inc": {"notification_fence": 1_i64}},
        )
        .session(&mut *session)
        .await?
        .matched_count
        == 1;
    if !exists {
        return Ok(false);
    }
    Ok(db
        .collection::<Document>(TRIGGERS)
        .find_one(doc! {"_id": &run.trigger_id, "user_id": &run.user_id})
        .projection(doc! {"_id": 1})
        .session(&mut *session)
        .await?
        .is_some())
}

/// Whether the thread's personal platform binding is still active for this
/// exact owner, generation and conversation (projection read, no write).
async fn platform_binding_live(
    db: &Database,
    session: &mut ClientSession,
    thread: &PlatformThread,
    conversation_id: &str,
) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(PLATFORM_BINDINGS)
        .find_one(doc! {
            "_id": &thread.binding_id, "user_id": &thread.user_id,
            "generation": thread.binding_generation, "conversation_id": conversation_id,
            "state": "active",
        })
        .projection(doc! {"_id": 1})
        .session(&mut *session)
        .await?
        .is_some())
}

/// Live owner and notification stamp, read with a projection and no write.
async fn live_channel(
    db: &Database,
    session: &mut ClientSession,
    channel_id: &str,
) -> AppResult<Option<Document>> {
    Ok(db
        .collection::<Document>(CHANNELS)
        .find_one(doc! {"_id": channel_id, "status": {"$in": LIVE_CHANNEL_STATUSES.to_vec()}})
        .projection(doc! {"user_id": 1, "notification_epoch": 1, "binding_id": 1})
        .session(&mut *session)
        .await?)
}

/// Exact-chat removal deletes this fence row. Retirement/rebinding instead
/// changes the channel epoch; readers reject a producer snapshot that raced it.
async fn fence_channel_thread(
    db: &Database,
    session: &mut ClientSession,
    channel_id: &str,
    partition: &str,
) -> AppResult<Option<(Document, String)>> {
    let Some(thread) = db
        .collection::<Document>(CHANNEL_THREADS)
        .find_one_and_update(
            doc! {"channel_id": channel_id, "partition": partition},
            doc! {"$inc": {"notification_fence": 1_i64}},
        )
        .projection(doc! {"_id": 1})
        .session(&mut *session)
        .await?
    else {
        return Ok(None);
    };
    let Some(channel) = live_channel(db, session, channel_id).await? else {
        return Ok(None);
    };
    Ok(thread
        .get_str("_id")
        .ok()
        .map(|id| (channel.clone(), id.to_owned())))
}

/// A destroyed agent produces no further updates. This read is skew-safe:
/// destroy writes every thread of the agent, including the conversation the
/// calling settlement transaction replaces, so one of the two transactions
/// retries and observes the other.
async fn agent_live(db: &Database, session: &mut ClientSession, agent_id: &str) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(AGENTS)
        .find_one(doc! {"_id": agent_id, "destroyed_at": bson::Bson::Null})
        .projection(doc! {"_id": 1})
        .session(&mut *session)
        .await?
        .is_some())
}

/// Turn settlement (`finish_turn_inner`) and the `turn_lost` reclaim: a reply
/// settled in an owner-visible thread by a turn the owner did not start from
/// the app. Uses the flag snapshot taken at admission (no reads when off),
/// except for an organization guest lane whose audience is the route admin.
pub async fn record_turn_settled_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &AssistantConversation,
    turn: &ActiveTurn,
    message: &AssistantMessage,
) -> AppResult<()> {
    // A channel chat: the thread's own channel, or, for a Channel-origin turn
    // on the agent's home thread, the chat the owner wrote from (owner DMs).
    // Event and orchestrator turns keep a stale delivery preference out of it.
    let channel = row.channel.as_ref().or(match turn.origin {
        TurnOrigin::Channel => row.reply_channel.as_ref(),
        _ => None,
    });
    let org_guest = channel
        .and_then(|channel| channel.org_execution.as_ref())
        .is_some_and(|execution| execution.guest);
    if (turn.notifications_enabled != Some(true) && !org_guest)
        || super::channel_guest_access::is_hosted_conversation_namespace(&row.id)
        || row.guest_model_setup
        || row.collaboration.is_some()
        || row.group_id.is_some()
        || message.role != "assistant"
    {
        return Ok(());
    }
    // A linked platform chat (owner DMs through a manager bot) proves itself
    // with the turn's server-authored origin on the thread's own binding.
    let platform = row.platform_thread.as_ref().filter(|thread| {
        turn.platform_origin
            .as_ref()
            .is_some_and(|origin| origin.thread == **thread)
    });
    match turn.origin {
        // The owner is in the app for a web turn; a run's terminal transition
        // covers trigger turns; hidden member threads are covered by the group
        // transcript.
        TurnOrigin::User if platform.is_none() => return Ok(()),
        TurnOrigin::Trigger | TurnOrigin::Group => return Ok(()),
        TurnOrigin::User | TurnOrigin::Orchestrator | TurnOrigin::Event | TurnOrigin::Channel => {}
    }
    let outcome = Some(
        match message.error_code.as_deref() {
            Some("cancelled") => "cancelled",
            Some(_) => "failed",
            None => "completed",
        }
        .to_owned(),
    );
    let (audience, kind, source) = if let Some(channel) = channel {
        if org_guest {
            // The linking admin's flag decides before the channel is fenced:
            // a disabled feed costs one projection read and no write (D8).
            let Some(live) = live_channel(db, session, &channel.nyxbot_channel_id).await? else {
                return Ok(());
            };
            let Some(admin) = live.get_str("user_id").ok() else {
                return Ok(());
            };
            if !enabled(db, admin).await? {
                return Ok(());
            }
        }
        let Some((live, thread_id)) =
            fence_channel_thread(db, session, &channel.nyxbot_channel_id, &channel.partition)
                .await?
        else {
            return Ok(());
        };
        let Some(channel_owner) = live.get_str("user_id").ok().map(str::to_owned) else {
            return Ok(());
        };
        let channel_epoch = live.get_i64("notification_epoch").unwrap_or(0);
        let channel_binding_id = live.get_str("binding_id").ok().map(str::to_owned);
        if let Some(execution) = channel.org_execution.as_ref() {
            // Organization lanes: a guest's hidden lane is not the acting
            // person's; the linking admin who owns the route is told, and the
            // row references only the channel's public transcript (the
            // sanitized copy published in this same transaction). Members are
            // told about their own lane.
            let (audience, lane, conversation_id) = if execution.guest {
                (channel_owner, LANE_ORG_GUEST, None)
            } else {
                (row.user_id.clone(), LANE_ORG_MEMBER, Some(row.id.clone()))
            };
            (
                audience,
                NotificationKind::ChatUpdate,
                NotificationSource {
                    source_type: SourceType::ChannelChat,
                    id: thread_id.clone(),
                    conversation_id,
                    channel_id: Some(channel.nyxbot_channel_id.clone()),
                    channel_epoch,
                    channel_binding_id,
                    thread_id: Some(thread_id),
                    lane: Some(lane.into()),
                    agent_id: Some(execution.agent_id.clone()),
                    message_id: Some(message.id.clone()),
                    turn_id: Some(turn.turn_id.clone()),
                    ..Default::default()
                },
            )
        } else {
            (
                row.user_id.clone(),
                NotificationKind::ChatUpdate,
                NotificationSource {
                    source_type: SourceType::ChannelChat,
                    id: row.id.clone(),
                    conversation_id: Some(row.id.clone()),
                    channel_id: Some(channel.nyxbot_channel_id.clone()),
                    channel_epoch,
                    channel_binding_id,
                    thread_id: Some(thread_id),
                    agent_id: row.agent_id.clone(),
                    message_id: Some(message.id.clone()),
                    turn_id: Some(turn.turn_id.clone()),
                    ..Default::default()
                },
            )
        }
    } else if let Some(thread) = platform {
        // The reply was read in the platform chat. The binding must still be
        // live and bound to this exact thread (the saved-reply settlement in
        // this transaction wrote it); unlink purges by binding id, so a
        // settlement that lands after unlink records nothing (D7).
        if thread.user_id != row.user_id
            || !platform_binding_live(db, session, thread, &row.id).await?
        {
            return Ok(());
        }
        (
            row.user_id.clone(),
            NotificationKind::ChatUpdate,
            NotificationSource {
                source_type: SourceType::ChannelChat,
                id: row.id.clone(),
                conversation_id: Some(row.id.clone()),
                agent_id: row.agent_id.clone(),
                message_id: Some(message.id.clone()),
                turn_id: Some(turn.turn_id.clone()),
                platform_binding_id: Some(thread.binding_id.clone()),
                platform_binding_generation: Some(thread.binding_generation),
                ..Default::default()
            },
        )
    } else {
        if let Some(agent_id) = row.agent_id.as_deref()
            && !agent_live(db, session, agent_id).await?
        {
            return Ok(());
        }
        (
            row.user_id.clone(),
            NotificationKind::AgentUpdate,
            NotificationSource {
                source_type: SourceType::Conversation,
                id: row.id.clone(),
                conversation_id: Some(row.id.clone()),
                agent_id: row.agent_id.clone(),
                message_id: Some(message.id.clone()),
                turn_id: Some(turn.turn_id.clone()),
                ..Default::default()
            },
        )
    };
    record_in_session(
        db,
        session,
        NewRow {
            user_id: &audience,
            kind,
            source,
            id: None,
            outcome,
            reason: message.error_code.clone(),
            card_expires_at: None,
            push: PushPlan::Pending,
        },
    )
    .await
}

fn run_kind(run: &TriggerRun) -> Option<NotificationKind> {
    match run.outcome {
        RunOutcome::Completed => Some(NotificationKind::AutomationResult),
        // The owner cancelled it themselves.
        RunOutcome::Failed if run.reason.as_deref() == Some("cancelled") => None,
        RunOutcome::Failed => Some(NotificationKind::AutomationProblem),
        RunOutcome::Skipped
            if run
                .reason
                .as_deref()
                .is_some_and(|reason| ACTIONABLE_SKIP_REASONS.contains(&reason)) =>
        {
            Some(NotificationKind::AutomationProblem)
        }
        RunOutcome::Skipped | RunOutcome::Pending | RunOutcome::Started | RunOutcome::Waiting => {
            None
        }
    }
}

fn run_source(run: &TriggerRun) -> NotificationSource {
    NotificationSource {
        source_type: SourceType::Trigger,
        id: run.trigger_id.clone(),
        conversation_id: run.thread_id.clone(),
        trigger_id: Some(run.trigger_id.clone()),
        agent_id: run.agent_id.clone(),
        run_id: Some(run.id.clone()),
        turn_id: run.turn_id.clone(),
        ..Default::default()
    }
}

/// Trigger run terminal transition (`trigger_schedule::finish_update`): one
/// row per run. A run whose own delivery is push gets no second push.
pub async fn record_run_terminal_in_session(
    db: &Database,
    session: &mut ClientSession,
    run: &TriggerRun,
) -> AppResult<()> {
    let Some(kind) = run_kind(run) else {
        return Ok(());
    };
    if !enabled(db, &run.user_id).await? {
        return Ok(());
    }
    if !fence_run(db, session, run).await? {
        return Ok(());
    }
    let push = if matches!(run.deliver_to, DeliverTo::Notification) {
        PushPlan::Skipped("run_delivers_push")
    } else {
        PushPlan::Pending
    };
    record_in_session(
        db,
        session,
        NewRow {
            user_id: &run.user_id,
            kind,
            source: run_source(run),
            id: Some(deterministic_id("run", &run.id)),
            outcome: Some(run.outcome.as_str().to_owned()),
            reason: run.reason.clone(),
            card_expires_at: None,
            push,
        },
    )
    .await
}

/// Automatic trigger pause (`record_terminal_in_session`): the trigger row
/// is already written in this transaction, and the existing pause notice
/// already pushes, so this row never pushes again.
pub async fn record_run_paused_in_session(
    db: &Database,
    session: &mut ClientSession,
    run: &TriggerRun,
    notice_id: &str,
    reason: &str,
) -> AppResult<()> {
    if !enabled(db, &run.user_id).await? {
        return Ok(());
    }
    record_in_session(
        db,
        session,
        NewRow {
            user_id: &run.user_id,
            kind: NotificationKind::AutomationProblem,
            source: run_source(run),
            id: Some(deterministic_id("pause", notice_id)),
            outcome: Some("paused".into()),
            reason: Some(reason.to_owned()),
            card_expires_at: None,
            push: PushPlan::Skipped("pause_notice_push"),
        },
    )
    .await
}

/// A pending owner action card was inserted (`request_candidate_in_session`,
/// which already writes the conversation's authority fence). The admission
/// flag snapshot is reused when the thread has a live turn.
pub async fn record_card_pending_in_session(
    db: &Database,
    session: &mut ClientSession,
    card: &AssistantAcknowledgement,
    conversation: &AssistantConversation,
) -> AppResult<()> {
    if card.status != "pending"
        || super::channel_guest_access::is_hosted_conversation_namespace(&conversation.id)
    {
        return Ok(());
    }
    let audience = conversation
        .collaboration
        .as_ref()
        .map_or(conversation.user_id.as_str(), |binding| {
            binding.original_requester_id.as_str()
        });
    let snapshot = conversation
        .active_turn
        .as_ref()
        .filter(|_| audience == conversation.user_id)
        .and_then(|turn| turn.notifications_enabled);
    let enabled = match snapshot {
        Some(enabled) => enabled,
        None => self::enabled(db, audience).await?,
    };
    if !enabled {
        return Ok(());
    }
    let (source_type, id) = card_visible_source(conversation);
    let channel_id = conversation
        .channel
        .as_ref()
        .or(conversation.reply_channel.as_ref())
        .map(|channel| channel.nyxbot_channel_id.clone());
    let channel = match channel_id.as_deref() {
        Some(id) => match live_channel(db, session, id).await? {
            Some(channel) => Some(channel),
            None => return Ok(()),
        },
        None => None,
    };
    record_in_session(
        db,
        session,
        NewRow {
            user_id: audience,
            kind: NotificationKind::NeedsDecision,
            source: NotificationSource {
                source_type,
                id,
                conversation_id: Some(conversation.id.clone()),
                // Channel unlink and group deletion purge by these references.
                channel_id,
                channel_epoch: channel
                    .as_ref()
                    .and_then(|c| c.get_i64("notification_epoch").ok())
                    .unwrap_or(0),
                channel_binding_id: channel
                    .as_ref()
                    .and_then(|c| c.get_str("binding_id").ok())
                    .map(str::to_owned),
                group_id: conversation.group_id.clone().or_else(|| {
                    conversation
                        .collaboration
                        .as_ref()
                        .map(|binding| binding.group_id.clone())
                }),
                // Unlinking the platform chat purges its decisions too.
                platform_binding_id: conversation
                    .platform_thread
                    .as_ref()
                    .map(|thread| thread.binding_id.clone()),
                platform_binding_generation: conversation
                    .platform_thread
                    .as_ref()
                    .map(|thread| thread.binding_generation),
                agent_id: conversation.agent_id.clone(),
                card_id: Some(card.id.clone()),
                api_key_id: Some(card.api_key_id.clone()),
                run_id: card
                    .automation_work
                    .as_ref()
                    .map(|work| work.run_id.clone())
                    .or_else(|| card.trigger_run_id.clone()),
                turn_id: card.creation_turn_id.clone(),
                ..Default::default()
            },
            id: Some(deterministic_id("card", &card.id)),
            outcome: None,
            reason: Some(card.kind.clone()),
            card_expires_at: Some(card.expires_at),
            push: PushPlan::Pending,
        },
    )
    .await
}

/// The visible source a decision row belongs to (D6): a card raised through
/// a hidden group member thread or collaboration slot is the group's (the
/// sidebar marks the group and opening it reads the card), a card in a
/// channel thread is that chat's, and a private thread is itself.
/// `source.conversation_id` keeps the exact thread for purge and card joins.
fn card_visible_source(conversation: &AssistantConversation) -> (SourceType, String) {
    if let Some(group) = conversation.group_id.as_ref() {
        (SourceType::Group, group.clone())
    } else if let Some(binding) = conversation.collaboration.as_ref() {
        (SourceType::CollaborationGroup, binding.group_id.clone())
    } else if conversation.channel.is_some() || conversation.platform_thread.is_some() {
        (SourceType::ChannelChat, conversation.id.clone())
    } else {
        (SourceType::Conversation, conversation.id.clone())
    }
}

/// Which decision rows a resolution applies to.
pub enum CardScope<'a> {
    Ids(&'a [String]),
    Conversation(&'a str),
    Conversations(&'a [&'a str]),
    ApiKey(&'a str),
    Run(&'a str),
}

fn card_filter(scope: &CardScope<'_>) -> Document {
    let mut filter = doc! {
        fields::KIND: NotificationKind::NeedsDecision.as_str(),
        "resolved_at": bson::Bson::Null,
    };
    match scope {
        CardScope::Ids(ids) => {
            filter.insert(fields::SOURCE_CARD_ID, doc! {"$in": ids.to_vec()});
        }
        CardScope::Conversation(id) => {
            filter.insert(fields::SOURCE_CONVERSATION_ID, *id);
        }
        CardScope::Conversations(ids) => {
            filter.insert(fields::SOURCE_CONVERSATION_ID, doc! {"$in": ids.to_vec()});
        }
        CardScope::ApiKey(id) => {
            filter.insert(fields::SOURCE_API_KEY_ID, *id);
        }
        CardScope::Run(id) => {
            filter.insert(fields::SOURCE_RUN_ID, *id);
        }
    }
    filter
}

/// Resolving is the row's last activity: it is seen, and retention restarts
/// from now (the card no longer needs to outlive its timeout).
fn resolution_update(now: DateTime<Utc>, resolution: &str) -> Document {
    doc! {"$set": {
        "resolved_at": bson_date(now), "resolution": resolution,
        "unread": false, "updated_at": bson_date(now),
        "expires_at": bson_date(now + Duration::days(RETENTION_DAYS)),
    }}
}

/// Close decision rows whose card was decided, expired or superseded.
pub async fn resolve_cards(
    db: &Database,
    scope: CardScope<'_>,
    resolution: &str,
    session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let collection = db.collection::<Document>(COLLECTION_NAME);
    let action = collection.update_many(
        card_filter(&scope),
        resolution_update(Utc::now(), resolution),
    );
    match session {
        Some(session) => action.session(session).await?,
        None => action.await?,
    };
    Ok(())
}

pub async fn resolve_cards_in_session(
    db: &Database,
    session: &mut ClientSession,
    scope: CardScope<'_>,
    resolution: &str,
) -> AppResult<()> {
    resolve_cards(db, scope, resolution, Some(session)).await
}

/// Mirror of the lazy card timeout (`acknowledgements::expire`): rows whose
/// card deadline passed are resolved without a join.
pub async fn resolve_expired_cards(
    db: &Database,
    user_id: &str,
    conversation: Option<&str>,
) -> AppResult<()> {
    let now = Utc::now();
    let mut filter = doc! {
        fields::USER_ID: user_id,
        fields::KIND: NotificationKind::NeedsDecision.as_str(),
        "resolved_at": bson::Bson::Null,
        "card_expires_at": {"$lte": bson_date(now)},
    };
    if let Some(conversation) = conversation {
        filter.insert(fields::SOURCE_CONVERSATION_ID, conversation);
    }
    db.collection::<Document>(COLLECTION_NAME)
        .update_many(filter, resolution_update(now, "expired"))
        .await?;
    Ok(())
}

/// A member's reply or notice entered a personal or organization web group
/// transcript (`append_following_bound`, which already writes the group).
pub async fn record_group_reply_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    group: &AssistantGroup,
    message: &GroupMessage,
) -> AppResult<()> {
    // Member replies and member notices ("researcher stopped."); the group's
    // own lifecycle notices (creation, membership) carry no agent and are the
    // owner's own doing, never an update.
    if group.collaboration.is_some()
        || !matches!(message.role.as_str(), "agent" | "notice")
        || message.agent_id.is_none()
    {
        return Ok(());
    }
    if !enabled(db, owner).await? {
        return Ok(());
    }
    record_in_session(
        db,
        session,
        NewRow {
            user_id: owner,
            kind: NotificationKind::AgentUpdate,
            source: NotificationSource {
                source_type: SourceType::Group,
                id: group.id.clone(),
                group_id: Some(group.id.clone()),
                agent_id: message.agent_id.clone(),
                message_id: Some(message.id.clone()),
                seq: Some(message.seq),
                ..Default::default()
            },
            id: None,
            outcome: Some(
                if message.role == "notice" {
                    "failed"
                } else {
                    "completed"
                }
                .into(),
            ),
            reason: None,
            card_expires_at: None,
            push: PushPlan::Pending,
        },
    )
    .await
}

/// An agent's public reply in a collaboration group reached the person who
/// asked (`runtime::publish_reply`, which already writes the group).
pub async fn record_collaboration_reply_in_session(
    db: &Database,
    session: &mut ClientSession,
    requester: &str,
    group: &AssistantGroup,
    message: &GroupMessage,
) -> AppResult<()> {
    if !matches!(message.role.as_str(), "agent" | "notice") || !enabled(db, requester).await? {
        return Ok(());
    }
    record_in_session(
        db,
        session,
        NewRow {
            user_id: requester,
            kind: NotificationKind::AgentUpdate,
            source: NotificationSource {
                source_type: SourceType::CollaborationGroup,
                id: group.id.clone(),
                group_id: Some(group.id.clone()),
                agent_id: message.agent_id.clone(),
                message_id: Some(message.id.clone()),
                seq: Some(message.seq),
                ..Default::default()
            },
            id: None,
            outcome: Some(
                if message.role == "notice" {
                    "failed"
                } else {
                    "completed"
                }
                .into(),
            ),
            reason: None,
            card_expires_at: None,
            push: PushPlan::Pending,
        },
    )
    .await
}

/// A collaboration post mentioned `user_id` (`notifications::enqueue`, which
/// runs in the post's transaction after the group was written).
pub async fn record_mention_in_session(
    db: &Database,
    session: &mut ClientSession,
    user_id: &str,
    group: &AssistantGroup,
    message: &GroupMessage,
) -> AppResult<()> {
    if !enabled(db, user_id).await? {
        return Ok(());
    }
    record_in_session(
        db,
        session,
        NewRow {
            user_id,
            kind: NotificationKind::GroupMention,
            source: NotificationSource {
                source_type: SourceType::CollaborationGroup,
                id: group.id.clone(),
                group_id: Some(group.id.clone()),
                agent_id: message.agent_id.clone(),
                message_id: Some(message.id.clone()),
                seq: Some(message.seq),
                ..Default::default()
            },
            id: None,
            outcome: None,
            reason: None,
            card_expires_at: None,
            push: PushPlan::Pending,
        },
    )
    .await
}

/// Delete rows by any stored field (purge paths own the filter).
pub async fn purge(
    db: &Database,
    filter: Document,
    session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let collection = db.collection::<Document>(COLLECTION_NAME);
    let action = collection.delete_many(filter);
    match session {
        Some(session) => action.session(session).await?,
        None => action.await?,
    };
    Ok(())
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

fn strip_links(text: &str) -> String {
    // `[label](url)` and `![alt](url)` keep only their label.
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        let (before, after) = rest.split_at(start);
        let before = before.strip_suffix('!').unwrap_or(before);
        out.push_str(before);
        let Some(close) = after.find("](") else {
            out.push_str(after);
            return out;
        };
        let label = &after[1..close];
        let Some(end) = after[close..].find(')') else {
            out.push_str(after);
            return out;
        };
        out.push_str(label);
        rest = &after[close + end + 1..];
    }
    out.push_str(rest);
    out
}

/// One safe line of at most [`PREVIEW_CHARS`] scalars: markdown markers,
/// control and bidi characters removed, whitespace collapsed.
pub fn preview_text(raw: &str) -> String {
    let mut joined = String::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        let trimmed = trimmed.trim_start_matches(['#', '>']).trim_start();
        let trimmed = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed);
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(trimmed);
    }
    let cleaned: String = strip_links(&joined)
        .chars()
        .filter(|c| {
            // Whitespace controls (tabs, newlines) separate words below;
            // other controls and bidi overrides are dropped.
            (!c.is_control() || c.is_whitespace())
                && !matches!(c, '`' | '*' | '~' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= PREVIEW_CHARS {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(PREVIEW_CHARS - 1).collect();
    out.push('…');
    out
}

fn label(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

/// Owner-safe copy for scheduler, delivery and model failure codes.
pub fn reason_copy(code: &str) -> String {
    match code {
        "grace_expired" => "Skipped: the run could not start within its grace window (budget, capacity or a busy thread).".into(),
        "queue_full" => "Skipped: a previous run was still queued.".into(),
        "owner_unavailable" => "Skipped: the account was unavailable.".into(),
        "target_unavailable" => "Skipped: the agent is no longer available.".into(),
        "assistant_disabled" => "Skipped: the assistant engine is disabled for this account.".into(),
        "turn_lost" => "The run's turn was lost before it finished.".into(),
        "thread_deleted" => "The run's thread was deleted before it finished.".into(),
        "delivery_interrupted" | "result_delivery_interrupted" => {
            "The result was saved, but its delivery was interrupted.".into()
        }
        "result_delivery_failed" => "The result was saved, but its chat delivery failed.".into(),
        "confirmation_expired" => "A confirmation card expired before the run could continue.".into(),
        "confirmation_denied" => "A confirmation was denied, so the run stopped.".into(),
        "target_changed" => "The automation was changed while the run waited.".into(),
        "turn_start_failed" => "The run could not start a turn.".into(),
        "async_operation_failed" => "An asynchronous service operation of the run failed.".into(),
        "coordinator_timeout" => "The run reached its one-hour deadline.".into(),
        "continuation_limit_exceeded" => "The run reached its continuation limit.".into(),
        "coordinator_protocol_unsupported" => "The run used an unsupported completion protocol.".into(),
        code if code.starts_with("push_") => automation::message(code).into(),
        code => TurnError::new(code).message.to_string(),
    }
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct ListQuery {
    pub include_agent_grants: bool,
    pub include_workspace_asks: bool,
    pub cursor: Option<String>,
    pub limit: usize,
    pub unread_only: bool,
    /// Only unresolved rows; for decision rows also only cards that have not
    /// timed out. Seen (read) pending cards remain included.
    pub pending_only: bool,
    pub kinds: Option<Vec<NotificationKind>>,
    pub since: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SourceDto {
    #[serde(rename = "type")]
    pub source_type: &'static str,
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sender_fallback: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub title_fallback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    pub conversation_id: Option<String>,
    pub group_id: Option<String>,
    pub channel_id: Option<String>,
    pub trigger_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotificationActor {
    #[serde(rename = "type")]
    pub actor_type: &'static str,
    pub id: Option<String>,
    pub name: String,
    pub display_name: Option<String>,
    /// Agent actors only; absent means clients derive the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<super::assistant_avatar_service::AvatarView>,
    pub kind: Option<String>,
}

impl NotificationActor {
    fn system() -> Self {
        Self {
            actor_type: "system",
            id: None,
            name: "NyxID".into(),
            display_name: None,
            avatar: None,
            kind: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NotificationItem {
    pub id: String,
    pub kind: &'static str,
    pub count: i64,
    pub source: SourceDto,
    pub actor: NotificationActor,
    pub platform: Option<String>,
    pub participants: Vec<NotificationActor>,
    pub outcome: Option<String>,
    pub reason: Option<String>,
    pub title: String,
    pub preview: String,
    pub url: String,
    pub read: bool,
    pub resolved: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ListPage {
    pub items: Vec<NotificationItem>,
    pub next_cursor: Option<String>,
    pub as_of: String,
}

fn encode_cursor(row: &AssistantNotification) -> String {
    format!("{}|{}", row.updated_at.timestamp_millis(), row.id)
}

fn parse_cursor(cursor: &str) -> AppResult<(bson::DateTime, String)> {
    let invalid = || AppError::BadRequest("Invalid cursor".into());
    let (millis, id) = cursor.split_once('|').ok_or_else(invalid)?;
    let millis: i64 = millis.parse().map_err(|_| invalid())?;
    if id.is_empty() || id.len() > 64 {
        return Err(invalid());
    }
    Ok((bson::DateTime::from_millis(millis), id.to_owned()))
}

pub fn parse_kinds(value: &str) -> AppResult<Vec<NotificationKind>> {
    let mut kinds = Vec::new();
    for part in value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let kind = NotificationKind::parse(part)
            .ok_or_else(|| AppError::BadRequest(format!("Unknown notification kind: {part}")))?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    Ok(kinds)
}

/// One page, newest activity first: one row query plus at most one batched
/// lookup per referenced collection, live ownership checks, and purge of rows
/// whose source no longer exists.
pub async fn list(state: &AppState, user_id: &str, query: &ListQuery) -> AppResult<ListPage> {
    let as_of = Utc::now();
    let limit = query.limit.clamp(1, MAX_LIST_LIMIT);
    let mut filter = doc! {fields::USER_ID: user_id};
    filter.extend(public_notification_sources());
    if query.unread_only {
        filter.insert("unread", true);
    }
    let mut clauses: Vec<Document> = Vec::new();
    if query.pending_only || query.unread_only {
        filter.insert("resolved_at", bson::Bson::Null);
        clauses.push(doc! {"$or": [
            {fields::KIND: {"$ne": NotificationKind::NeedsDecision.as_str()}},
            {"card_expires_at": {"$gt": bson_date(as_of)}},
            {"source.type":"workspace_ask"},
        ]});
    }
    if let Some(kinds) = query.kinds.as_ref().filter(|kinds| !kinds.is_empty()) {
        filter.insert(
            fields::KIND,
            doc! {"$in": kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>()},
        );
    }
    if let Some(since) = query.since {
        filter.insert("updated_at", doc! {"$gte": bson_date(since)});
    }
    if let Some(cursor) = query.cursor.as_deref() {
        let (at, id) = parse_cursor(cursor)?;
        clauses.push(doc! {"$or": [
            {"updated_at": {"$lt": at}},
            {"updated_at": at, "_id": {"$lt": id}},
        ]});
    }
    if !clauses.is_empty() {
        filter.insert("$and", clauses);
    }
    let page_size = limit as i64 + 1;
    let mut workspace = filter.clone();
    workspace.extend(super::guild::notices::open_filter());
    let page = vec![
        doc! {"$match": filter},
        doc! {"$sort": {"updated_at": -1, "_id": -1}},
        doc! {"$limit": page_size},
    ];
    let mut pipeline = page;
    if query.include_agent_grants {
        let guest_page = pipeline.clone();
        pipeline.extend([
            doc! {"$unionWith": {"coll": GUEST_NOTIFICATIONS, "pipeline": guest_page}},
            doc! {"$sort": {"updated_at": -1, "_id": -1}},
            doc! {"$limit": page_size},
        ]);
    }
    if query.include_workspace_asks {
        pipeline.extend([
            doc! {"$unionWith":{"coll":super::assistant_service_execution::COLLECTION,"pipeline":[
                {"$match":workspace},{"$sort":{"updated_at":-1,"_id":-1}},{"$limit":page_size}
            ]}},
            doc! {"$sort":{"updated_at":-1,"_id":-1}},
            doc! {"$limit":page_size},
        ]);
    }
    let mut rows: Vec<AssistantNotification> = state
        .db
        .collection::<Document>(COLLECTION_NAME)
        .aggregate(pipeline)
        .with_type()
        .await?
        .try_collect()
        .await?;
    let next_cursor = if rows.len() > limit {
        rows.truncate(limit);
        rows.last().map(encode_cursor)
    } else {
        None
    };
    let mut items = resolve_items(state, user_id, rows).await?;
    if query.pending_only || query.unread_only {
        // A card decided elsewhere a moment ago is no longer pending.
        items.retain(|item| !item.resolved);
    }
    Ok(ListPage {
        items,
        next_cursor,
        as_of: rfc3339(as_of),
    })
}

struct Lookups {
    conversations: HashMap<String, Document>,
    groups: HashMap<String, AssistantGroup>,
    runs: HashMap<String, Document>,
    triggers: HashMap<String, Document>,
    cards: HashMap<String, Document>,
    messages: HashMap<String, Document>,
    /// Assistant replies of automation runs, by `{conversation_id}|{turn_id}`.
    replies: HashMap<String, Document>,
    group_messages: HashMap<String, Document>,
    /// Sanitized organization channel transcript entries, by message id.
    org_messages: HashMap<String, Document>,
    agents: HashMap<String, Document>,
    /// Channel chats by `nyxbot_threads._id`.
    threads: HashMap<String, Document>,
    channels: HashMap<String, Document>,
    platform_bindings: HashMap<String, Document>,
    /// The person's active membership role per organization owner id.
    memberships: HashMap<String, String>,
    /// Organization owners that are active organization users.
    active_orgs: HashSet<String>,
}

async fn load_documents(
    db: &Database,
    collection: &str,
    filter: Document,
    projection: Document,
) -> AppResult<Vec<Document>> {
    Ok(db
        .collection::<Document>(collection)
        .find(filter)
        .projection(projection)
        .await?
        .try_collect()
        .await?)
}

fn by_id(rows: Vec<Document>) -> HashMap<String, Document> {
    rows.into_iter()
        .filter_map(|row| {
            row.get_str("_id")
                .ok()
                .map(|id| (id.to_owned(), row.clone()))
        })
        .collect()
}

fn ids(set: &HashSet<String>) -> Vec<String> {
    set.iter().cloned().collect()
}

fn org_of_conversation(conversation: &Document, user_id: &str) -> Option<String> {
    conversation
        .get_str("agent_owner_id")
        .ok()
        .filter(|org| *org != user_id)
        .map(str::to_owned)
}

fn org_of_group(group: &AssistantGroup) -> Option<String> {
    (crate::services::assistant_group_kind::classify(group)
        == crate::services::assistant_group_kind::GroupKind::Organization)
        .then(|| group.user_id.clone())
}

/// Roles the typed `OrgMembership` deserializes; anything else is not a member.
const MEMBER_ROLES: [&str; 3] = ["admin", "member", "viewer"];

fn org_of_channel(channel: &Document) -> Option<String> {
    channel
        .get_document("org_specialist")
        .ok()
        .and_then(|binding| binding.get_str("org_id").ok())
        .map(str::to_owned)
}

async fn load_lookups(
    db: &Database,
    user_id: &str,
    rows: &[AssistantNotification],
) -> AppResult<Lookups> {
    let mut conversation_ids = HashSet::new();
    let mut group_ids = HashSet::new();
    let mut run_ids = HashSet::new();
    let mut trigger_ids = HashSet::new();
    let mut card_ids = HashSet::new();
    let mut message_ids = HashSet::new();
    let mut org_message_ids = HashSet::new();
    let mut reply_pairs: Vec<(String, String)> = Vec::new();
    let mut group_message_ids = HashSet::new();
    let mut agent_ids = HashSet::new();
    let mut channel_ids = HashSet::new();
    let mut thread_ids = HashSet::new();
    let mut platform_binding_ids = HashSet::new();
    for row in rows {
        let source = &row.source;
        if let Some(id) = &source.platform_binding_id {
            platform_binding_ids.insert(id.clone());
        }
        if let Some(id) = &source.conversation_id {
            conversation_ids.insert(id.clone());
        }
        if let Some(id) = &source.group_id {
            group_ids.insert(id.clone());
        }
        if let Some(id) = &source.trigger_id {
            trigger_ids.insert(id.clone());
        }
        if let Some(id) = &source.agent_id {
            agent_ids.insert(id.clone());
        }
        if let Some(id) = &source.channel_id {
            channel_ids.insert(id.clone());
        }
        if let Some(id) = &source.thread_id {
            thread_ids.insert(id.clone());
        }
        match row.kind {
            NotificationKind::AutomationResult | NotificationKind::AutomationProblem => {
                if let Some(id) = &source.run_id {
                    run_ids.insert(id.clone());
                }
                if let (Some(thread), Some(turn)) = (&source.conversation_id, &source.turn_id)
                    && row.kind == NotificationKind::AutomationResult
                {
                    reply_pairs.push((thread.clone(), turn.clone()));
                }
            }
            NotificationKind::NeedsDecision => {
                if let Some(id) = &source.card_id {
                    card_ids.insert(id.clone());
                }
            }
            NotificationKind::AgentUpdate | NotificationKind::ChatUpdate
                if source.group_id.is_none() =>
            {
                if let Some(id) = &source.message_id {
                    if source.lane.is_some() {
                        org_message_ids.insert(id.clone());
                    } else {
                        message_ids.insert(id.clone());
                    }
                }
            }
            NotificationKind::AgentUpdate
            | NotificationKind::ChatUpdate
            | NotificationKind::GroupMention => {
                if let Some(id) = &source.message_id {
                    group_message_ids.insert(id.clone());
                }
            }
        }
    }
    let conversations = if conversation_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                CONVERSATIONS,
                doc! {"_id": {"$in": ids(&conversation_ids)}},
                doc! {"_id": 1, "user_id": 1, "title": 1, "agent_id": 1, "agent_owner_id": 1,
                "collaboration.original_requester_id": 1, "channel.nyxbot_channel_id": 1,
                "channel.platform": 1, "group_id": 1, "platform_thread.binding_id": 1,
                "platform_thread.binding_generation": 1, "platform_thread.user_id": 1,
                "platform_thread.platform": 1},
            )
            .await?,
        )
    };
    let groups: HashMap<String, AssistantGroup> = if group_ids.is_empty() {
        HashMap::new()
    } else {
        db.collection::<AssistantGroup>(GROUPS)
            .find(doc! {"_id": {"$in": ids(&group_ids)}})
            .await?
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .map(|group| (group.id.clone(), group))
            .collect()
    };
    let runs = if run_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                RUNS,
                doc! {"_id": {"$in": ids(&run_ids)}},
                doc! {"_id": 1, "user_id": 1, "label": 1, "outcome": 1, "reason": 1,
                "thread_id": 1, "turn_id": 1, "agent_id": 1, "trigger_id": 1,
                "notification_delivery.reason": 1},
            )
            .await?,
        )
    };
    let triggers = if trigger_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                TRIGGERS,
                doc! {"_id": {"$in": ids(&trigger_ids)}},
                doc! {"_id": 1, "user_id": 1, "label": 1, "status": 1},
            )
            .await?,
        )
    };
    let cards = if card_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                ACKS,
                doc! {"_id": {"$in": ids(&card_ids)}},
                doc! {"_id": 1, "user_id": 1, "summary": 1, "status": 1, "expires_at": 1,
                "conversation_id": 1},
            )
            .await?,
        )
    };
    // One read of `assistant_messages` serves both previews by message id
    // and automation replies by conversation and turn (<= 1 query per
    // referenced collection).
    let (messages, replies) = if message_ids.is_empty() && reply_pairs.is_empty() {
        (HashMap::new(), HashMap::new())
    } else {
        let mut clauses: Vec<Document> = Vec::new();
        if !message_ids.is_empty() {
            clauses.push(doc! {"_id": {"$in": ids(&message_ids)}});
        }
        if !reply_pairs.is_empty() {
            let pairs: Vec<Document> = reply_pairs
                .iter()
                .map(|(thread, turn)| doc! {"conversation_id": thread, "turn_id": turn})
                .collect();
            clauses.push(doc! {"user_id": user_id, "role": "assistant", "$or": pairs});
        }
        let wanted_pairs: HashSet<String> = reply_pairs
            .iter()
            .map(|(thread, turn)| format!("{thread}|{turn}"))
            .collect();
        let mut messages = HashMap::new();
        let mut replies = HashMap::new();
        for row in load_documents(
            db,
            MESSAGES,
            doc! {"$or": clauses},
            doc! {"_id": 1, "text": 1, "status": 1, "error_code": 1, "conversation_id": 1,
            "turn_id": 1, "role": 1, "user_id": 1},
        )
        .await?
        {
            if let Ok(id) = row.get_str("_id")
                && message_ids.contains(id)
            {
                messages.insert(id.to_owned(), row.clone());
            }
            if row.get_str("role").ok() == Some("assistant")
                && row.get_str("user_id").ok() == Some(user_id)
                && let (Ok(thread), Ok(turn)) =
                    (row.get_str("conversation_id"), row.get_str("turn_id"))
            {
                let key = format!("{thread}|{turn}");
                if wanted_pairs.contains(&key) {
                    replies.insert(key, row);
                }
            }
        }
        (messages, replies)
    };
    let group_messages = if group_message_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                GROUP_MESSAGES,
                doc! {"_id": {"$in": ids(&group_message_ids)}},
                doc! {"_id": 1, "text": 1, "role": 1, "group_id": 1, "agent_id": 1,
                "author_user_id": 1, "author_display_name": 1},
            )
            .await?,
        )
    };
    let org_messages = if org_message_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                ORG_CHANNEL_MESSAGES,
                doc! {"_id": {"$in": ids(&org_message_ids)}},
                doc! {"_id": 1, "text": 1, "role": 1, "channel_id": 1},
            )
            .await?,
        )
    };
    // Resolve crew avatars in the same agent batch as the speaking actors.
    for group in groups.values() {
        agent_ids.extend(group.member_agent_ids.iter().cloned());
    }
    for message in group_messages.values() {
        if let Ok(id) = message.get_str("agent_id") {
            agent_ids.insert(id.to_owned());
        }
    }
    for conversation in conversations.values() {
        if let Ok(id) = conversation.get_str("agent_id") {
            agent_ids.insert(id.to_owned());
        }
    }
    let mut agent_projection = doc! {"_id": 1, "name": 1, "display_name": 1, "avatar": 1, "kind": 1, "destroyed_at": 1, "user_id": 1};
    if rows
        .iter()
        .any(|row| row.source.source_type == SourceType::AgentGrants)
    {
        agent_projection.insert("guest_approval_refusals", 1);
        agent_projection.insert("grants", 1);
    }
    let agents = if agent_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                AGENTS,
                doc! {"_id": {"$in": ids(&agent_ids)}},
                agent_projection,
            )
            .await?,
        )
    };
    let threads = if thread_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                CHANNEL_THREADS,
                doc! {"_id": {"$in": ids(&thread_ids)}},
                doc! {"_id": 1, "conversation_id": 1, "title": 1, "kind": 1, "channel_id": 1},
            )
            .await?,
        )
    };
    let channels = if channel_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                CHANNELS,
                doc! {"_id": {"$in": ids(&channel_ids)}},
                doc! {"_id": 1, "user_id": 1, "platform": 1, "bot_label": 1, "status": 1,
                "org_specialist.org_id": 1, "notification_epoch": 1, "binding_id": 1},
            )
            .await?,
        )
    };
    let platform_bindings = if platform_binding_ids.is_empty() {
        HashMap::new()
    } else {
        by_id(
            load_documents(
                db,
                PLATFORM_BINDINGS,
                doc! {"_id": {"$in": ids(&platform_binding_ids)}},
                doc! {"user_id": 1, "generation": 1, "conversation_id": 1, "state": 1},
            )
            .await?,
        )
    };
    // Organization access is evaluated in memory from one membership read and
    // one active-organization read, never per source.
    let mut org_ids: HashSet<String> = HashSet::new();
    org_ids.extend(
        conversations
            .values()
            .filter_map(|conversation| org_of_conversation(conversation, user_id)),
    );
    org_ids.extend(groups.values().filter_map(org_of_group));
    org_ids.extend(channels.values().filter_map(org_of_channel));
    org_ids.extend(
        rows.iter()
            .filter(|row| row.source.source_type == SourceType::AgentGrants)
            .filter_map(|row| {
                agents
                    .get(row.source.agent_id.as_deref()?)?
                    .get_str("user_id")
                    .ok()
            })
            .filter(|owner| *owner != user_id)
            .map(str::to_owned),
    );
    let (memberships, active_orgs): (HashMap<String, String>, HashSet<String>) =
        if org_ids.is_empty() {
            (HashMap::new(), HashSet::new())
        } else {
            let memberships = load_documents(
                db,
                ORG_MEMBERSHIPS,
                doc! {"org_user_id": {"$in": ids(&org_ids)}, "member_user_id": user_id,
                "revoked_at": bson::Bson::Null},
                doc! {"org_user_id": 1, "role": 1},
            )
            .await?
            .into_iter()
            .filter_map(|row| {
                let org = row.get_str("org_user_id").ok()?.to_owned();
                let role = row.get_str("role").ok()?;
                MEMBER_ROLES.contains(&role).then(|| (org, role.to_owned()))
            })
            .collect();
            let active_orgs = load_documents(
                db,
                USERS,
                doc! {"_id": {"$in": ids(&org_ids)}, "is_active": true, "user_type": "org"},
                doc! {"_id": 1},
            )
            .await?
            .into_iter()
            .filter_map(|row| row.get_str("_id").ok().map(str::to_owned))
            .collect();
            (memberships, active_orgs)
        };
    Ok(Lookups {
        conversations,
        groups,
        runs,
        triggers,
        cards,
        messages,
        replies,
        group_messages,
        org_messages,
        agents,
        threads,
        channels,
        platform_bindings,
        memberships,
        active_orgs,
    })
}

impl Lookups {
    /// `resolve_owner_access(..).can_read()` in memory: an active organization
    /// with an active membership of the person.
    fn org_member(&self, org: &str) -> bool {
        self.active_orgs.contains(org) && self.memberships.contains_key(org)
    }

    fn org_admin(&self, org: &str) -> bool {
        self.active_orgs.contains(org)
            && self
                .memberships
                .get(org)
                .is_some_and(|role| role == "admin")
    }

    /// Live access to a conversation row: its owner or collaboration
    /// requester, and for organization-owned agents a current member.
    fn conversation_visible(&self, user_id: &str, conversation: &Document) -> bool {
        let owner = conversation.get_str("user_id").unwrap_or_default();
        let requester = conversation
            .get_document("collaboration")
            .ok()
            .and_then(|binding| binding.get_str("original_requester_id").ok());
        if owner != user_id && requester != Some(user_id) {
            return false;
        }
        match org_of_conversation(conversation, user_id) {
            Some(org) => self.org_member(&org),
            None => true,
        }
    }

    /// Group read authorization through the structural classifier: personal
    /// owner, collaboration participant (exact marker version only), or
    /// organization participant with a current membership. Unknown markers
    /// are never readable.
    fn group_visible(&self, user_id: &str, group: &AssistantGroup) -> bool {
        use crate::services::assistant_group_kind::{GroupKind, classify};
        let participant = group.participant_user_ids.iter().any(|id| id == user_id);
        match classify(group) {
            GroupKind::Collaboration => participant,
            GroupKind::Organization => participant && self.org_member(&group.user_id),
            GroupKind::Personal => group.user_id == user_id,
            GroupKind::Unsupported => false,
        }
    }
}

fn agent_title(agents: &HashMap<String, Document>, agent_id: Option<&str>) -> Option<String> {
    let agent = agents.get(agent_id?)?;
    let name = agent
        .get_str("display_name")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| agent.get_str("name").ok())?;
    Some(label(name, 80))
}

fn channel_label(channel: &Document) -> String {
    channel
        .get_str("bot_label")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| channel.get_str("platform").ok())
        .map(|value| label(value, 60))
        .unwrap_or_else(|| "Chat".into())
}

/// A row of a linked platform chat must still describe the thread's own
/// binding (id, generation, owner); a relinked or foreign thread hides it.
fn platform_thread_matches(
    lookups: &Lookups,
    conversation: &Document,
    source: &NotificationSource,
    user_id: &str,
) -> bool {
    let Some(binding) = source.platform_binding_id.as_deref() else {
        return true;
    };
    let Some(live) = lookups.platform_bindings.get(binding) else {
        return false;
    };
    if live.get_str("state").ok() != Some("active")
        || live.get_str("user_id").ok() != Some(user_id)
        || live.get_str("conversation_id").ok() != source.conversation_id.as_deref()
        || live.get_i64("generation").ok() != source.platform_binding_generation
    {
        return false;
    }
    conversation
        .get_document("platform_thread")
        .ok()
        .is_some_and(|thread| {
            thread.get_str("binding_id").ok() == Some(binding)
                && thread.get_i64("binding_generation").ok() == source.platform_binding_generation
                && thread.get_str("user_id").ok() == Some(user_id)
        })
}

fn platform_label(platform: &str) -> String {
    match platform {
        "telegram" => "Telegram".into(),
        "slack" => "Slack".into(),
        "discord" => "Discord".into(),
        "whatsapp" => "WhatsApp".into(),
        "lark" => "Lark".into(),
        "feishu" => "Feishu".into(),
        "x" => "X".into(),
        other => label(other, 24),
    }
}

fn message_preview(message: &Document) -> String {
    let text = message.get_str("text").unwrap_or_default();
    if (message.get_str("status").ok() == Some("failed") || text.trim().is_empty())
        && let Ok(code) = message.get_str("error_code")
    {
        return preview_text(&TurnError::new(code).message);
    }
    preview_text(text)
}

enum Built {
    Item {
        item: Box<NotificationItem>,
        /// A decision row whose card settled without its hook: the label to
        /// record lazily.
        resolve: Option<&'static str>,
    },
    /// The source no longer exists: delete the row.
    Purge,
    /// The person can no longer see the source: hide the row.
    Hidden,
}

fn item(
    row: &AssistantNotification,
    label_text: String,
    title: String,
    preview: String,
    url: String,
    resolved: bool,
) -> NotificationItem {
    NotificationItem {
        id: row.id.clone(),
        kind: row.kind.as_str(),
        count: row.count,
        source: SourceDto {
            source_type: row.source.source_type.as_str(),
            id: row.source.id.clone(),
            label: label_text,
            sender_fallback: false,
            title_fallback: false,
            ask_id: row.source.workspace_ask.as_ref().map(|a| a.ask.clone()),
            work_item_id: row
                .source
                .workspace_ask
                .as_ref()
                .and_then(|a| a.item.clone()),
            conversation_id: row.source.conversation_id.clone(),
            group_id: row.source.group_id.clone(),
            channel_id: row.source.channel_id.clone(),
            trigger_id: row.source.trigger_id.clone(),
            run_id: match row.kind {
                NotificationKind::AutomationResult | NotificationKind::AutomationProblem => {
                    row.source.run_id.clone()
                }
                _ => None,
            },
            agent_id: row.source.agent_id.clone(),
        },
        actor: NotificationActor::system(),
        platform: None,
        participants: Vec::new(),
        outcome: row.outcome.clone(),
        reason: row.reason.clone(),
        title,
        preview,
        url,
        read: row.read_at.is_some(),
        resolved,
        created_at: rfc3339(row.created_at),
        updated_at: rfc3339(row.updated_at),
    }
}

enum ChannelState<'a> {
    /// The channel document is gone: real retirement, the row goes.
    Absent,
    /// Present but not live (`failed` is repairable): the row hides.
    Retired,
    Live(&'a Document),
}

fn channel_state<'a>(lookups: &'a Lookups, source: &NotificationSource) -> ChannelState<'a> {
    match source
        .channel_id
        .as_deref()
        .and_then(|id| lookups.channels.get(id))
    {
        None => ChannelState::Absent,
        Some(channel)
            if channel.get_i64("notification_epoch").unwrap_or(0) != source.channel_epoch =>
        {
            ChannelState::Absent
        }
        Some(channel)
            if channel
                .get_str("status")
                .is_ok_and(|status| LIVE_CHANNEL_STATUSES.contains(&status)) =>
        {
            ChannelState::Live(channel)
        }
        Some(_) => ChannelState::Retired,
    }
}

/// How a decision row settles when its card is no longer pending and no
/// hook recorded it (decided on another replica, timed out, or withdrawn).
fn card_resolution(status: &str) -> &'static str {
    match status {
        "pending" | "expired" => "expired",
        "allowed" | "allowed_pending_attachment" | "denied" | "used" | "completed" => "decided",
        _ => "superseded",
    }
}

fn ready(item: NotificationItem) -> Built {
    Built::Item {
        item: Box::new(item),
        resolve: None,
    }
}

fn build_source(
    user_id: &str,
    frontend: &str,
    row: &AssistantNotification,
    lookups: &Lookups,
    now: DateTime<Utc>,
) -> Built {
    let source = &row.source;
    let resolved = row.resolved_at.is_some();
    if source.channel_id.is_some() && matches!(channel_state(lookups, source), ChannelState::Absent)
    {
        return Built::Purge;
    }
    match row.kind {
        NotificationKind::AgentUpdate if source.source_type == SourceType::AgentGrants => {
            let Some((agent_id, service_id)) = source
                .agent_id
                .as_deref()
                .zip(source.refusal_service_id.as_deref())
            else {
                return Built::Purge;
            };
            let Some(agent) = lookups.agents.get(agent_id) else {
                return Built::Purge;
            };
            if agent.get_datetime("destroyed_at").is_ok() {
                return Built::Purge;
            }
            let Some(owner) = agent.get_str("user_id").ok() else {
                return Built::Hidden;
            };
            if owner != user_id && !lookups.org_admin(owner) {
                return Built::Hidden;
            }
            let granted = agent.get_document("grants").ok().is_some_and(|grants| {
                ["service_ids", "platform_service_ids"].iter().any(|field| {
                    grants
                        .get_array(field)
                        .is_ok_and(|ids| ids.iter().any(|id| id.as_str() == Some(service_id)))
                })
            });
            if !granted {
                return Built::Purge;
            }
            let Some(signal) = agent
                .get_document("guest_approval_refusals")
                .ok()
                .and_then(|signals| signals.get_document(service_id).ok())
            else {
                return Built::Purge;
            };
            let service = signal.get_str("service_name").unwrap_or(service_id);
            let method = signal.get_str("method").unwrap_or("HTTP");
            let template = signal
                .get_str("path_template")
                .unwrap_or("(unlisted route)");
            let url = AssistantPage::AgentDetails {
                agent: agent_id,
                tab: super::assistant_links::AGENT_DETAILS_GRANTS,
            }
            .url(frontend);
            let preview = preview_text(&format!(
                "{service} · {method} {template}. Allow this operation with a service rule or change the connection owner’s approval setting."
            ));
            ready(item(
                row,
                service.into(),
                "Guest call refused for approval".into(),
                preview,
                url,
                resolved,
            ))
        }
        NotificationKind::ChatUpdate if source.lane.is_some() => {
            // Organization channel lane: the row references the chat's public
            // transcript only; a guest's hidden lane is never read.
            let Some(thread) = source
                .thread_id
                .as_deref()
                .and_then(|id| lookups.threads.get(id))
            else {
                return Built::Purge;
            };
            let channel = match channel_state(lookups, source) {
                ChannelState::Absent => return Built::Purge,
                ChannelState::Retired => return Built::Hidden,
                ChannelState::Live(channel) => channel,
            };
            let visible = match source.lane.as_deref() {
                // The route admin must still administer the channel's organization.
                Some(LANE_ORG_GUEST) => {
                    channel.get_str("user_id").ok() == Some(user_id)
                        && org_of_channel(channel).is_some_and(|org| lookups.org_admin(&org))
                }
                Some(LANE_ORG_MEMBER) => match source
                    .conversation_id
                    .as_deref()
                    .and_then(|id| lookups.conversations.get(id))
                {
                    Some(conversation) => lookups.conversation_visible(user_id, conversation),
                    None => return Built::Purge,
                },
                _ => false,
            };
            if !visible {
                return Built::Hidden;
            }
            let preview = source
                .message_id
                .as_deref()
                .and_then(|id| lookups.org_messages.get(id))
                .filter(|message| {
                    message.get_str("channel_id").ok() == source.channel_id.as_deref()
                })
                .map(|message| preview_text(message.get_str("text").unwrap_or_default()))
                .filter(|text| !text.is_empty())
                .or_else(|| {
                    row.reason
                        .as_deref()
                        .map(|code| preview_text(&TurnError::new(code).message))
                })
                .unwrap_or_default();
            let bot = channel_label(channel);
            let chat = thread
                .get_str("title")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| label(value, 60))
                .unwrap_or_else(|| "chat".into());
            let url = match source.agent_id.as_deref() {
                Some(agent) => AssistantPage::AgentDetails {
                    agent,
                    tab: AGENT_DETAILS_CHANNELS,
                }
                .url(frontend),
                None => AssistantPage::Agent { agent: None }.url(frontend),
            };
            ready(item(
                row,
                chat.clone(),
                format!("{bot} · {chat}"),
                preview,
                url,
                resolved,
            ))
        }
        NotificationKind::AgentUpdate | NotificationKind::ChatUpdate
            if source.group_id.is_none() =>
        {
            let Some(conversation) = source
                .conversation_id
                .as_deref()
                .and_then(|id| lookups.conversations.get(id))
            else {
                return Built::Purge;
            };
            if !lookups.conversation_visible(user_id, conversation)
                || !platform_thread_matches(lookups, conversation, source, user_id)
            {
                return Built::Hidden;
            }
            let conversation_id = source.conversation_id.clone().unwrap_or_default();
            let preview = source
                .message_id
                .as_deref()
                .and_then(|id| lookups.messages.get(id))
                .filter(|message| {
                    message.get_str("conversation_id").ok() == source.conversation_id.as_deref()
                })
                .map(message_preview)
                .or_else(|| {
                    row.reason
                        .as_deref()
                        .map(|code| preview_text(&TurnError::new(code).message))
                })
                .unwrap_or_default();
            let agent = agent_title(&lookups.agents, source.agent_id.as_deref());
            let (label_text, title) = if row.kind == NotificationKind::ChatUpdate
                && source.channel_id.is_none()
                && source.platform_binding_id.is_some()
            {
                // A linked platform chat: labelled by platform and agent.
                let platform = conversation
                    .get_document("platform_thread")
                    .ok()
                    .and_then(|thread| thread.get_str("platform").ok())
                    .map(platform_label)
                    .unwrap_or_else(|| "Chat".into());
                let who = agent
                    .clone()
                    .or_else(|| {
                        conversation
                            .get_str("title")
                            .ok()
                            .map(|value| label(value, 60))
                    })
                    .unwrap_or_else(|| "Agent".into());
                (who.clone(), format!("{platform} · {who}"))
            } else if row.kind == NotificationKind::ChatUpdate {
                let channel = match channel_state(lookups, source) {
                    ChannelState::Absent => return Built::Purge,
                    ChannelState::Retired => return Built::Hidden,
                    ChannelState::Live(channel) => channel,
                };
                let thread = match source.thread_id.as_deref() {
                    Some(id) => match lookups.threads.get(id) {
                        Some(thread) => Some(thread),
                        // The chat was removed; its history stays, the row goes.
                        None => return Built::Purge,
                    },
                    None => None,
                };
                let bot = channel_label(channel);
                let chat = thread
                    .and_then(|thread| thread.get_str("title").ok())
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| label(value, 60))
                    .or_else(|| {
                        conversation
                            .get_str("title")
                            .ok()
                            .map(|value| label(value, 60))
                    })
                    .unwrap_or_else(|| "chat".into());
                (chat.clone(), format!("{bot} · {chat}"))
            } else {
                let title = agent
                    .clone()
                    .or_else(|| {
                        conversation
                            .get_str("title")
                            .ok()
                            .map(|value| label(value, 80))
                    })
                    .unwrap_or_else(|| "Agent".into());
                (title.clone(), title)
            };
            let url = AssistantPage::Conversation {
                conversation: &conversation_id,
            }
            .url(frontend);
            ready(item(row, label_text, title, preview, url, resolved))
        }
        NotificationKind::AgentUpdate
        | NotificationKind::ChatUpdate
        | NotificationKind::GroupMention => {
            let Some(group) = source
                .group_id
                .as_deref()
                .and_then(|id| lookups.groups.get(id))
            else {
                return Built::Purge;
            };
            if !lookups.group_visible(user_id, group) {
                return Built::Hidden;
            }
            let preview = source
                .message_id
                .as_deref()
                .and_then(|id| lookups.group_messages.get(id))
                .filter(|message| message.get_str("group_id").ok() == source.group_id.as_deref())
                .map(|message| preview_text(message.get_str("text").unwrap_or_default()))
                .unwrap_or_default();
            let name = label(&group.name, 80);
            let title = if row.kind == NotificationKind::GroupMention {
                format!("Mention in {name}")
            } else {
                agent_title(&lookups.agents, source.agent_id.as_deref())
                    .map(|agent| format!("{agent} in {name}"))
                    .unwrap_or_else(|| name.clone())
            };
            let url = AssistantPage::Group { group: &group.id }.url(frontend);
            ready(item(row, name, title, preview, url, resolved))
        }
        NotificationKind::NeedsDecision => {
            let Some(conversation) = source
                .conversation_id
                .as_deref()
                .and_then(|id| lookups.conversations.get(id))
            else {
                return Built::Purge;
            };
            let Some(card) = source
                .card_id
                .as_deref()
                .and_then(|id| lookups.cards.get(id))
            else {
                return Built::Purge;
            };
            if !lookups.conversation_visible(user_id, conversation)
                || !platform_thread_matches(lookups, conversation, source, user_id)
            {
                return Built::Hidden;
            }
            // The card must be this thread's; anything else is hidden, never
            // deleted (only a missing card document is).
            if card.get_str("conversation_id").ok() != source.conversation_id.as_deref() {
                return Built::Hidden;
            }
            // A card raised in a group or channel chat also requires that
            // room's live access; a retained hidden lane never leaks it.
            let group = match source.group_id.as_deref() {
                Some(id) => match lookups.groups.get(id) {
                    Some(group) if lookups.group_visible(user_id, group) => Some(group),
                    Some(_) => return Built::Hidden,
                    None => return Built::Purge,
                },
                None => None,
            };
            if source.channel_id.is_some() {
                match channel_state(lookups, source) {
                    ChannelState::Absent => return Built::Purge,
                    ChannelState::Retired => return Built::Hidden,
                    ChannelState::Live(_) => {}
                }
            }
            let status = card.get_str("status").unwrap_or_default();
            let pending = status == "pending"
                && card
                    .get_datetime("expires_at")
                    .is_ok_and(|at| at.to_chrono() > now);
            let resolve = (!resolved && !pending).then(|| card_resolution(status));
            let resolved = resolved || !pending;
            let preview = preview_text(card.get_str("summary").unwrap_or_default());
            let title = agent_title(&lookups.agents, source.agent_id.as_deref())
                .or_else(|| {
                    conversation
                        .get_str("title")
                        .ok()
                        .map(|value| label(value, 80))
                })
                .unwrap_or_else(|| "Decision needed".into());
            let conversation_id = source.conversation_id.clone().unwrap_or_default();
            let card_id = source.card_id.clone().unwrap_or_default();
            let url = match group {
                // Group cards are decided on the visible group page, never
                // through the hidden member thread.
                Some(group) => AssistantPage::Group { group: &group.id }.url(frontend),
                None => AssistantPage::ReviewCard {
                    conversation: &conversation_id,
                    card: &card_id,
                }
                .url(frontend),
            };
            Built::Item {
                item: Box::new(item(row, title.clone(), title, preview, url, resolved)),
                resolve,
            }
        }
        NotificationKind::AutomationResult | NotificationKind::AutomationProblem => {
            let Some(trigger) = source
                .trigger_id
                .as_deref()
                .and_then(|id| lookups.triggers.get(id))
            else {
                return Built::Purge;
            };
            // Ownership is evaluated here, never by a lookup filter: a
            // mismatch hides the row, only a missing document deletes it.
            if trigger.get_str("user_id").ok() != Some(user_id) {
                return Built::Hidden;
            }
            let run = source.run_id.as_deref().and_then(|id| lookups.runs.get(id));
            if run.is_none() && row.outcome.as_deref() != Some("paused") {
                return Built::Purge;
            }
            if let Some(run) = run
                && (run.get_str("user_id").ok() != Some(user_id)
                    || run.get_str("trigger_id").ok() != source.trigger_id.as_deref())
            {
                return Built::Hidden;
            }
            let title = run
                .and_then(|run| run.get_str("label").ok())
                .or_else(|| trigger.get_str("label").ok())
                .map(|value| label(value, 80))
                .unwrap_or_else(|| "Automation".into());
            let reason = row
                .reason
                .as_deref()
                .or_else(|| run.and_then(|run| run.get_str("reason").ok()));
            let preview = match row.outcome.as_deref() {
                Some("completed") => source
                    .conversation_id
                    .as_deref()
                    .zip(source.turn_id.as_deref())
                    .and_then(|(thread, turn)| lookups.replies.get(&format!("{thread}|{turn}")))
                    .map(message_preview)
                    .unwrap_or_else(|| "Completed.".into()),
                Some("paused") => format!(
                    "Automation paused: {}",
                    reason.map(reason_copy).unwrap_or_default()
                ),
                _ => reason
                    .map(reason_copy)
                    .unwrap_or_else(|| "The run did not complete.".into()),
            };
            let url = match source.conversation_id.as_deref() {
                Some(conversation) if lookups.conversations.contains_key(conversation) => {
                    AssistantPage::Conversation { conversation }.url(frontend)
                }
                _ => AssistantPage::Automations {
                    setup: None,
                    agent: source.agent_id.as_deref(),
                }
                .url(frontend),
            };
            ready(item(
                row,
                title.clone(),
                title,
                preview_text(&preview),
                url,
                resolved,
            ))
        }
    }
}

fn agent_identity(lookups: &Lookups, id: &str) -> Option<NotificationActor> {
    let agent = lookups.agents.get(id)?;
    if agent
        .get("destroyed_at")
        .is_some_and(|value| !matches!(value, bson::Bson::Null))
    {
        return None;
    }
    let kind = agent
        .get_str("kind")
        .ok()
        .filter(|kind| matches!(*kind, "nyxbot" | "specialist"))?;
    Some(NotificationActor {
        actor_type: "agent",
        id: Some(id.to_owned()),
        name: label(agent.get_str("name").unwrap_or("Agent"), 80),
        display_name: agent
            .get_str("display_name")
            .ok()
            .filter(|name| !name.trim().is_empty())
            .map(|name| label(name, 80)),
        avatar: agent
            .get_document("avatar")
            .ok()
            .and_then(|avatar| bson::from_document(avatar.clone()).ok())
            .map(|avatar| super::assistant_avatar_service::AvatarView::from(&avatar)),
        kind: Some(kind.to_owned()),
    })
}

/// Enrich only a visible DTO; no identity or platform escapes the source ACL.
fn build(
    user_id: &str,
    frontend: &str,
    row: &AssistantNotification,
    lookups: &Lookups,
    now: DateTime<Utc>,
) -> Built {
    if super::channel_guest_access::is_hosted_conversation_namespace(&row.source.id)
        || row
            .source
            .conversation_id
            .as_deref()
            .is_some_and(super::channel_guest_access::is_hosted_conversation_namespace)
    {
        return Built::Hidden;
    }
    let mut built = build_source(user_id, frontend, row, lookups, now);
    if let Built::Item { item, .. } = &mut built {
        let source = &row.source;
        let conversation = source
            .conversation_id
            .as_ref()
            .and_then(|id| lookups.conversations.get(id));
        let group = source
            .group_id
            .as_ref()
            .and_then(|id| lookups.groups.get(id));
        item.platform = source
            .channel_id
            .as_ref()
            .and_then(|id| lookups.channels.get(id))
            .and_then(|channel| channel.get_str("platform").ok())
            .or_else(|| {
                conversation
                    .and_then(|thread| thread.get_document("platform_thread").ok())
                    .and_then(|platform| platform.get_str("platform").ok())
            })
            .map(str::to_owned);
        if let Some(group) = group {
            item.source.label = label(&group.name, 80);
            item.participants = group
                .member_agent_ids
                .iter()
                .filter_map(|id| agent_identity(lookups, id))
                .take(3)
                .collect();
        } else if source.channel_id.is_none()
            && let Some(title) = conversation
                .and_then(|thread| thread.get_str("title").ok())
                .filter(|title| !title.trim().is_empty())
        {
            item.source.label = label(title, 80);
        }
        item.actor = if matches!(
            row.kind,
            NotificationKind::AutomationResult | NotificationKind::AutomationProblem
        ) {
            NotificationActor {
                actor_type: "automation",
                id: source.trigger_id.clone(),
                name: item.title.clone(),
                display_name: None,
                avatar: None,
                kind: None,
            }
        } else {
            let message = source
                .message_id
                .as_ref()
                .and_then(|id| lookups.group_messages.get(id))
                .filter(|message| message.get_str("group_id").ok() == source.group_id.as_deref());
            let agent_id = source
                .agent_id
                .as_deref()
                .or_else(|| message.and_then(|message| message.get_str("agent_id").ok()))
                .or_else(|| conversation.and_then(|thread| thread.get_str("agent_id").ok()));
            agent_id
                .and_then(|id| agent_identity(lookups, id))
                .unwrap_or_else(|| {
                    // Human mentions use the already-authorized public transcript's author.
                    if agent_id.is_none()
                        && let Some(message) = message
                        && message.get_str("role").ok() == Some("user")
                        && let Ok(name) = message.get_str("author_display_name")
                    {
                        return NotificationActor {
                            actor_type: "person",
                            id: message.get_str("author_user_id").ok().map(str::to_owned),
                            name: label(name, 80),
                            display_name: None,
                            avatar: None,
                            kind: None,
                        };
                    }
                    NotificationActor::system()
                })
        };
    }
    built
}

fn workspace_item(
    row: &AssistantNotification,
    view: super::guild::notices::Preview,
) -> NotificationItem {
    let mut built = item(
        row,
        view.title.clone(),
        view.title,
        preview_text(&view.question),
        view.url,
        false,
    );
    built.reason = Some(format!("workspace_{}", view.kind));
    built.actor.name = view.sender;
    built.source.sender_fallback = view.sender_fallback;
    built.source.title_fallback = view.title_fallback;
    built
}

/// Build DTOs for `rows` (already selected for `user_id`), purging rows whose
/// source is gone and hiding rows the person can no longer see.
pub async fn resolve_items(
    state: &AppState,
    user_id: &str,
    rows: Vec<AssistantNotification>,
) -> AppResult<Vec<NotificationItem>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let db = &state.db;
    let mut workspace = Box::pin(super::guild::notices::previews(state, user_id, &rows)).await?;
    let lookups = load_lookups(db, user_id, &rows).await?;
    let now = Utc::now();
    let mut items = Vec::with_capacity(rows.len());
    let mut purge_ids = HashMap::<String, Vec<String>>::new();
    let mut resolve: HashMap<&'static str, Vec<String>> = HashMap::new();
    for row in &rows {
        if row.source.source_type == SourceType::WorkspaceAsk {
            if let Some(view) = workspace.remove(&row.id) {
                items.push(workspace_item(row, view));
            }
            continue;
        }
        match build(user_id, &state.config.frontend_url, row, &lookups, now) {
            Built::Item {
                item: built,
                resolve: label,
            } => {
                if let Some(label) = label {
                    resolve.entry(label).or_default().push(row.id.clone());
                }
                items.push(*built);
            }
            Built::Purge => purge_ids
                .entry(feed_collection(&row.source).into())
                .or_default()
                .push(row.id.clone()),
            Built::Hidden => {}
        }
    }
    for (collection, ids) in purge_ids {
        db.collection::<Document>(&collection)
            .delete_many(doc! {"_id": {"$in": ids}, fields::USER_ID: user_id})
            .await?;
    }
    for (label, ids) in resolve {
        // The card is no longer pending (decided elsewhere, timed out or
        // withdrawn) and no hook recorded it.
        db.collection::<Document>(COLLECTION_NAME)
            .update_many(
                doc! {"_id": {"$in": ids}, fields::USER_ID: user_id,
                "resolved_at": bson::Bson::Null},
                resolution_update(now, label),
            )
            .await?;
    }
    Ok(items)
}

// ---------------------------------------------------------------------------
// Summary and read state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct SourceUnread {
    pub source_type: String,
    pub id: String,
    pub conversation_id: Option<String>,
    pub unread: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub unread_count: i64,
    pub unread_count_truncated: bool,
    pub needs_decision_count: i64,
    pub by_kind: BTreeMap<String, i64>,
    pub by_source: Vec<SourceUnread>,
    pub by_source_truncated: bool,
}

fn count_of(doc: &Document, key: &str) -> i64 {
    doc.get_i64(key)
        .or_else(|_| doc.get_i32(key).map(i64::from))
        .unwrap_or(0)
}

fn lookup_by_id(from: &str, local: &str, as_: &str, projection: Document) -> Document {
    doc! {"$lookup": {
        "from": from, "localField": local, "foreignField": "_id",
        "pipeline": [{"$project": projection}], "as": as_,
    }}
}

fn public_notification_sources() -> Document {
    doc! {
        fields::SOURCE_CONVERSATION_ID: super::channel_guest_access::exclude_hosted_conversations(),
        fields::SOURCE_ID: super::channel_guest_access::exclude_hosted_conversations(),
    }
}

/// Keep the order of the feed index on each side of the union. Only the
/// combined newest activity enters the access checks. The overflow marker
/// carries no source data and contributes no weight to visible counts.
fn summary_inputs(user_id: &str, now: bson::DateTime, include_agent_grants: bool) -> Vec<Document> {
    let mut unread = public_notification_sources();
    unread.extend(doc! {fields::USER_ID: user_id, "unread": true, "resolved_at": bson::Bson::Null});
    let mut activity = unread.clone();
    let decision = NotificationKind::NeedsDecision.as_str();
    activity.insert(fields::KIND, doc! {"$ne": decision});
    let sort = doc! {"$sort": {"updated_at": -1, "_id": -1}};
    let limit = doc! {"$limit": SUMMARY_ACTIVITY + 1};
    let mut stages = vec![doc! {"$match": activity}, sort.clone(), limit.clone()];
    if include_agent_grants {
        let mut grants = stages.clone();
        grants.push(doc! {"$set":{"grant_agent":"$source.agent_id"}});
        stages.extend([
            doc! {"$unionWith": {"coll": GUEST_NOTIFICATIONS, "pipeline": grants}},
            sort,
            limit,
        ]);
    }

    // A run has its own TTL. Check every run, including its owner and
    // trigger, before sharing a trigger check across different run threads.
    let automation = doc! {"$in": ["$kind", [
        NotificationKind::AutomationResult.as_str(),
        NotificationKind::AutomationProblem.as_str(),
    ]]};
    let valid_run = doc! {"$cond": [
        {"$gt": [{"$size": "$run"}, 0]},
        {"$and": [
            {"$eq": [{"$first": "$run.user_id"}, user_id]},
            {"$eq": [{"$first": "$run.trigger_id"}, "$source.trigger_id"]},
        ]},
        {"$eq": ["$outcome", "paused"]},
    ]};
    let trigger = doc! {
        "type":"$source.type", "id":"$source.id", "trigger_id":"$source.trigger_id",
        "channel_id":"$source.channel_id", "channel_epoch":"$source.channel_epoch",
    };
    unread.extend(doc! {fields::KIND: decision, "card_expires_at":{"$gt":now}});
    stages.extend([
        doc! {"$facet": {
            "activity": [
                {"$limit": SUMMARY_ACTIVITY},
                lookup_by_id(RUNS, fields::SOURCE_RUN_ID, "run", doc! {"user_id": 1, "trigger_id": 1}),
                {"$match":{"$expr":{"$cond":[&automation, valid_run, true]}}},
                {"$group":{
                    "_id":{"$cond":[automation, trigger, {"kind":"$kind", "source":"$source"}]},
                    "kind":{"$first":"$kind"}, "source":{"$first":"$source"},
                    "grant_agent":{"$first":"$grant_agent"}, "kinds":{"$push":"$kind"},
                    "weight":{"$sum":1},
                }},
            ],
            "overflow": [{"$skip": SUMMARY_ACTIVITY}, {"$count":"overflow"}],
        }},
        doc! {"$project":{"rows":{"$concatArrays":["$activity","$overflow"]}}},
        doc! {"$unwind":"$rows"},
        doc! {"$replaceWith":"$rows"},
        doc! {"$unionWith":{"coll":COLLECTION_NAME,"pipeline":[
            {"$match":unread}, {"$set":{"weight":1,"kinds":["$kind"]}}
        ]}},
    ]);
    if include_agent_grants {
        stages.push(lookup_by_id(
            AGENTS,
            "grant_agent",
            "specialist",
            doc! {"user_id":1,"destroyed_at":1,"grants":1,"guest_approval_refusals":1},
        ));
        stages.push(doc! {"$set":{"specialist0":{"$first":"$specialist"}}});
    }
    stages
}

/// The summary's live access check, mirroring [`Lookups`] inside the single
/// aggregate: every referenced parent is joined by id and the person's
/// current membership is joined for organization-owned sources.
fn summary_pipeline(
    user_id: &str,
    now: bson::DateTime,
    include_agent_grants: bool,
) -> Vec<Document> {
    let needs_decision = NotificationKind::NeedsDecision.as_str();
    let missing_or_null = |field: &str| doc! {"$in": [{"$type": field}, ["missing", "null"]]};
    let present = |array: &str| doc! {"$gt": [{"$size": array}, 0]};
    let org_active = present("$org_user");
    let member_ok = present("$membership");
    let admin_ok = doc! {"$gt": [{"$size": {"$filter": {
        "input": "$membership", "as": "m", "cond": {"$eq": ["$$m.role", "admin"]},
    }}}, 0]};
    let conv_ok = doc! {"$and": [
        present("$conv"),
        {"$or": [
            {"$eq": ["$conv0.user_id", user_id]},
            {"$eq": ["$conv0.collaboration.original_requester_id", user_id]},
        ]},
        {"$or": [
            missing_or_null("$conv0.agent_owner_id"),
            {"$eq": ["$conv0.agent_owner_id", user_id]},
            {"$and": [org_active.clone(), member_ok.clone()]},
        ]},
    ]};
    let participant = doc! {"$in": [user_id, {"$ifNull": ["$grp0.participant_user_ids", []]}]};
    // Mirrors `assistant_group_kind::classify`: an unknown marker version is
    // unsupported and never readable.
    let grp_ok = doc! {"$and": [
        present("$grp"),
        {"$switch": {"branches": [
            {"case": {"$not": [missing_or_null("$grp0.collaboration")]},
             "then": {"$and": [
                 {"$eq": ["$grp0.collaboration.version",
                          i64::from(crate::models::assistant_group_collaboration::VERSION)]},
                 participant.clone(),
             ]}},
            {"case": {"$not": [missing_or_null("$grp0.created_by_user_id")]},
             "then": {"$and": [participant, org_active.clone(), member_ok.clone()]}},
        ], "default": {"$eq": ["$grp0.user_id", user_id]}}},
    ]};
    // Linked platform chats: the thread still carries this exact binding.
    let platform_ok = doc! {"$and": [
        conv_ok.clone(),
        present("$platform_binding"),
        {"$eq": ["$platform_binding0.state", "active"]},
        {"$eq": ["$platform_binding0.user_id", user_id]},
        {"$eq": ["$platform_binding0.generation", "$source.platform_binding_generation"]},
        {"$eq": ["$platform_binding0.conversation_id", "$source.conversation_id"]},
        {"$not": [missing_or_null("$source.platform_binding_id")]},
        {"$eq": ["$conv0.platform_thread.binding_id", "$source.platform_binding_id"]},
        {"$eq": ["$conv0.platform_thread.binding_generation", "$source.platform_binding_generation"]},
        {"$eq": ["$conv0.platform_thread.user_id", user_id]},
    ]};
    let platform_bound = doc! {"$or": [
        missing_or_null("$source.platform_binding_id"),
        platform_ok.clone(),
    ]};
    let thread_ok = doc! {"$or": [
        missing_or_null("$source.thread_id"),
        present("$thread"),
    ]};
    let channel_stamp_ok = doc! {"$eq": [
        {"$ifNull": ["$chan0.notification_epoch", 0]},
        {"$ifNull": ["$source.channel_epoch", 0]},
    ]};
    let chan_ok = doc! {"$and": [
        channel_stamp_ok.clone(),
        present("$chan"),
        {"$in": ["$chan0.status", LIVE_CHANNEL_STATUSES.to_vec()]},
        thread_ok,
        {"$switch": {"branches": [
            {"case": {"$eq": ["$source.lane", LANE_ORG_GUEST]},
             "then": {"$and": [{"$eq": ["$chan0.user_id", user_id]}, org_active.clone(), admin_ok.clone()]}},
        ], "default": conv_ok.clone()}},
    ]};
    let trig_ok = doc! {"$and": [
        present("$trig"),
        {"$eq": ["$trig0.user_id", user_id]},
    ]};
    let chan_live = doc! {"$and": [
        channel_stamp_ok.clone(),
        present("$chan"),
        {"$in": ["$chan0.status", LIVE_CHANNEL_STATUSES.to_vec()]},
    ]};
    let card_ok = doc! {"$and": [
        conv_ok.clone(),
        platform_bound,
        {"$or": [missing_or_null("$source.group_id"), grp_ok.clone()]},
        {"$or": [missing_or_null("$source.channel_id"), chan_live]},
        present("$card"),
        {"$eq": ["$card0.conversation_id", "$source.conversation_id"]},
        {"$eq": ["$card0.status", "pending"]},
        {"$gt": ["$card0.expires_at", now]},
    ]};
    let visible = doc! {"$switch": {"branches": [
        {"case": {"$eq": ["$source.type", "agent_grants"]}, "then": {"$and": [
            present("$specialist"), missing_or_null("$specialist0.destroyed_at"),
            {"$or": [{"$eq": ["$specialist0.user_id", user_id]}, {"$and": [org_active, admin_ok]}]},
            {"$in": ["$source.refusal_service_id", {"$concatArrays": [{"$ifNull": ["$specialist0.grants.service_ids", []]}, {"$ifNull": ["$specialist0.grants.platform_service_ids", []]}]}]},
            {"$ne": [{"$type": {"$getField": {"field": "$source.refusal_service_id", "input": "$specialist0.guest_approval_refusals"}}}, "missing"]},
        ]}},
        {"case": {"$eq": ["$kind", needs_decision]}, "then": card_ok},
        {"case": {"$in": ["$kind", [
            NotificationKind::AutomationResult.as_str(),
            NotificationKind::AutomationProblem.as_str(),
        ]]}, "then": trig_ok},
        {"case": {"$eq": ["$kind", NotificationKind::ChatUpdate.as_str()]},
         "then": {"$cond": [missing_or_null("$source.channel_id"), platform_ok, chan_ok]}},
        {"case": {"$eq": ["$kind", NotificationKind::GroupMention.as_str()]}, "then": grp_ok.clone()},
    ], "default": {"$cond": [missing_or_null("$source.group_id"), conv_ok, grp_ok]}}};
    let org_of = doc! {"$ifNull": [
        "$specialist0.user_id", "$conv0.agent_owner_id",
        "$grp0.user_id", "$chan0.org_specialist.org_id", bson::Bson::Null,
    ]};
    let mut pipeline = summary_inputs(user_id, now, include_agent_grants);
    pipeline.extend([
        lookup_by_id(
            CONVERSATIONS,
            fields::SOURCE_CONVERSATION_ID,
            "conv",
            doc! {"user_id": 1, "agent_owner_id": 1, "collaboration.original_requester_id": 1,
            "platform_thread.binding_id": 1, "platform_thread.binding_generation": 1,
            "platform_thread.user_id": 1},
        ),
        lookup_by_id(
            GROUPS,
            fields::SOURCE_GROUP_ID,
            "grp",
            doc! {"user_id": 1, "participant_user_ids": 1, "collaboration": 1,
            "created_by_user_id": 1},
        ),
        lookup_by_id(
            CHANNELS,
            fields::SOURCE_CHANNEL_ID,
            "chan",
            doc! {"user_id": 1, "status": 1, "org_specialist.org_id": 1, "notification_epoch": 1, "binding_id": 1},
        ),
        lookup_by_id(
            CHANNEL_THREADS,
            fields::SOURCE_THREAD_ID,
            "thread",
            doc! {"_id": 1},
        ),
        lookup_by_id(
            TRIGGERS,
            fields::SOURCE_TRIGGER_ID,
            "trig",
            doc! {"user_id": 1},
        ),
        lookup_by_id(
            ACKS,
            fields::SOURCE_CARD_ID,
            "card",
            doc! {"status": 1, "expires_at": 1, "conversation_id": 1},
        ),
        lookup_by_id(
            PLATFORM_BINDINGS,
            fields::SOURCE_PLATFORM_BINDING_ID,
            "platform_binding",
            doc! {"user_id": 1, "generation": 1, "conversation_id": 1, "state": 1},
        ),
        doc! {"$addFields": {
            "platform_binding0": {"$arrayElemAt": ["$platform_binding", 0]},
            "conv0": {"$arrayElemAt": ["$conv", 0]},
            "grp0": {"$arrayElemAt": ["$grp", 0]},
            "chan0": {"$arrayElemAt": ["$chan", 0]},
            "trig0": {"$arrayElemAt": ["$trig", 0]},
            "card0": {"$arrayElemAt": ["$card", 0]},
        }},
        doc! {"$addFields": {"org_of": org_of}},
        doc! {"$lookup": {
            "from": ORG_MEMBERSHIPS, "let": {"org": "$org_of"},
            "pipeline": [
                {"$match": {"$expr": {"$and": [
                    {"$eq": ["$org_user_id", "$$org"]},
                    {"$eq": ["$member_user_id", user_id]},
                    {"$in": [{"$type": "$revoked_at"}, ["missing", "null"]]},
                    {"$in": ["$role", MEMBER_ROLES.to_vec()]},
                ]}}},
                {"$project": {"role": 1}},
            ],
            "as": "membership",
        }},
        doc! {"$lookup": {
            "from": USERS, "let": {"org": "$org_of"},
            "pipeline": [
                {"$match": {"$expr": {"$and": [
                    {"$eq": ["$_id", "$$org"]},
                    {"$eq": ["$is_active", true]},
                    {"$eq": ["$user_type", "org"]},
                ]}}},
                {"$project": {"_id": 1}},
            ],
            "as": "org_user",
        }},
        doc! {"$addFields": {"visible": {"$and": [visible, {"$or": [
            missing_or_null("$source.channel_id"),
            {"$and": [present("$chan"), channel_stamp_ok]},
        ]}]}}},
        doc! {"$match": {"$or":[{"visible":true},{"overflow":1}]}},
        doc! {"$facet": {
            "by_kind": [
                {"$unwind":"$kinds"},
                {"$group": {"_id": "$kinds", "unread": {"$sum": 1}}},
            ],
            "totals": [{"$group": {
                "_id": bson::Bson::Null,
                "unread": {"$sum": "$weight"},
                "overflow": {"$sum": "$overflow"},
                "needs_decision": {"$sum": {"$cond": [{"$eq": ["$kind", needs_decision]}, 1, 0]}},
            }}],
            "by_source": [
                {"$match":{"visible":true}},
                {"$group": {
                    "_id": {"type": "$source.type", "id": "$source.id"},
                    "conversation_id": {"$first": "$source.conversation_id"},
                    "unread": {"$sum": "$weight"},
                }},
                {"$sort": {"unread": -1, "_id.id": 1}},
                {"$limit": SUMMARY_SOURCES as i64 + 1},
            ],
        }},
    ]);
    pipeline
}

/// One aggregate: unseen active rows (timed-out cards excluded) whose source
/// the person can still see, unseen pending decisions, and a bounded
/// per-source breakdown for sidebar dots.
pub async fn summary(
    db: &Database,
    user_id: &str,
    include_agent_grants: bool,
) -> AppResult<Summary> {
    let mut by_kind: BTreeMap<String, i64> = NotificationKind::ALL
        .into_iter()
        .map(|kind| (kind.as_str().to_owned(), 0))
        .collect();
    let now = bson_date(Utc::now());
    let mut cursor = db
        .collection::<Document>(COLLECTION_NAME)
        .aggregate(summary_pipeline(user_id, now, include_agent_grants))
        .await?;
    let Some(result) = cursor.try_next().await? else {
        return Ok(Summary {
            unread_count: 0,
            unread_count_truncated: false,
            needs_decision_count: 0,
            by_kind,
            by_source: Vec::new(),
            by_source_truncated: false,
        });
    };
    let totals = result
        .get_array("totals")
        .ok()
        .and_then(|rows| rows.first())
        .and_then(bson::Bson::as_document);
    if let Ok(counts) = result.get_array("by_kind") {
        for entry in counts.iter().filter_map(bson::Bson::as_document) {
            if let Ok(kind) = entry.get_str("_id")
                && let Some(count) = by_kind.get_mut(kind)
            {
                *count = count_of(entry, "unread");
            }
        }
    }
    let mut by_source: Vec<SourceUnread> = result
        .get_array("by_source")
        .ok()
        .map(|rows| {
            rows.iter()
                .filter_map(bson::Bson::as_document)
                .filter_map(|row| {
                    let key = row.get_document("_id").ok()?;
                    Some(SourceUnread {
                        source_type: key.get_str("type").ok()?.to_owned(),
                        id: key.get_str("id").ok()?.to_owned(),
                        conversation_id: row.get_str("conversation_id").ok().map(str::to_owned),
                        unread: count_of(row, "unread"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let unread_count_truncated = totals.is_some_and(|doc| count_of(doc, "overflow") > 0);
    let by_source_truncated = unread_count_truncated || by_source.len() > SUMMARY_SOURCES;
    by_source.truncate(SUMMARY_SOURCES);
    Ok(Summary {
        unread_count: totals.map_or(0, |doc| count_of(doc, "unread")),
        unread_count_truncated,
        needs_decision_count: totals.map_or(0, |doc| count_of(doc, "needs_decision")),
        by_kind,
        by_source,
        by_source_truncated,
    })
}

pub(crate) async fn human_summary(
    state: &AppState,
    user: &str,
    grants: bool,
    asks: bool,
) -> AppResult<Summary> {
    let mut result = summary(&state.db, user, grants).await?;
    if asks {
        let counts = Box::pin(super::guild::notices::counts(state, user)).await?;
        for (id, unread) in counts {
            result.unread_count += unread;
            result.needs_decision_count += unread;
            *result.by_kind.entry("needs_decision".into()).or_default() += unread;
            if result.by_source.len() < SUMMARY_SOURCES {
                result.by_source.push(SourceUnread {
                    source_type: "workspace_ask".into(),
                    id,
                    conversation_id: None,
                    unread,
                });
            } else {
                result.by_source_truncated = true;
            }
        }
    }
    Ok(result)
}

/// Which rows a read marks.
#[derive(Clone, Debug)]
pub enum ReadScope {
    Ids(Vec<String>),
    Source {
        source_type: SourceType,
        id: String,
    },
    /// Everything that was already there when the person looked.
    All {
        before: DateTime<Utc>,
        include_agent_grants: bool,
        include_workspace_asks: bool,
    },
}

/// Mark rows seen. Idempotent; decision rows stay listed until resolved.
pub async fn mark_read(db: &Database, user_id: &str, scope: ReadScope) -> AppResult<u64> {
    let now = Utc::now();
    let mut filter = doc! {fields::USER_ID: user_id, "unread": true};
    filter.extend(public_notification_sources());
    let asks = match &scope {
        ReadScope::Ids(_) => true,
        ReadScope::Source { source_type, .. } => *source_type == SourceType::WorkspaceAsk,
        ReadScope::All {
            include_workspace_asks,
            ..
        } => *include_workspace_asks,
    };
    let include_agent_grants = match scope {
        ReadScope::Ids(ids) => {
            if ids.is_empty() || ids.len() > MAX_READ_IDS {
                return Err(AppError::BadRequest(format!(
                    "ids must contain between 1 and {MAX_READ_IDS} entries"
                )));
            }
            filter.insert("_id", doc! {"$in": ids});
            true // A push tap can acknowledge the specific row it opened.
        }
        ReadScope::Source { source_type, id } => {
            let mut matches = vec![doc! {
                fields::SOURCE_TYPE: source_type.as_str(), fields::SOURCE_ID: &id,
            }];
            match source_type {
                // Channel and automation rows of that thread are read with it.
                SourceType::Conversation => {
                    matches.push(doc! {fields::SOURCE_CONVERSATION_ID: &id});
                }
                // One group id covers personal, organization and collaboration rows.
                SourceType::Group | SourceType::CollaborationGroup => {
                    matches.push(doc! {fields::SOURCE_GROUP_ID: &id});
                }
                SourceType::ChannelChat
                | SourceType::Trigger
                | SourceType::AgentGrants
                | SourceType::WorkspaceAsk => {}
            }
            filter.insert("$or", matches);
            source_type == SourceType::AgentGrants
        }
        ReadScope::All {
            before,
            include_agent_grants,
            ..
        } => {
            filter.insert("updated_at", doc! {"$lte": bson_date(before)});
            include_agent_grants
        }
    };
    let update = doc! {"$set": {"unread": false, "read_at": bson_date(now)}};
    let mut count = 0;
    for collection in
        std::iter::once(COLLECTION_NAME).chain(include_agent_grants.then_some(GUEST_NOTIFICATIONS))
    {
        count += db
            .collection::<Document>(collection)
            .update_many(filter.clone(), update.clone())
            .await?
            .modified_count;
    }
    if asks {
        filter.extend(super::guild::notices::open_filter());
        count += db
            .collection::<Document>(super::assistant_service_execution::COLLECTION)
            .update_many(filter, update)
            .await?
            .modified_count;
    }
    Ok(count)
}

// ---------------------------------------------------------------------------
// Sweep: expired decisions and the durable push worker
// ---------------------------------------------------------------------------

pub fn push_preferred(preferences: &NotificationPushPreferences, kind: NotificationKind) -> bool {
    match kind {
        NotificationKind::AutomationResult => preferences.automation_result,
        NotificationKind::AutomationProblem => preferences.automation_problem,
        NotificationKind::NeedsDecision => preferences.needs_decision,
        NotificationKind::AgentUpdate => preferences.agent_update,
        NotificationKind::ChatUpdate => preferences.chat_update,
        NotificationKind::GroupMention => preferences.group_mention,
    }
}

fn push_source_slot(row: &AssistantNotification) -> String {
    format!("{}\u{1f}{}", row.user_id, row.source_key)
}

/// Compare-and-set the push barrier on a queued or claimed row.
async fn push_transition(
    db: &Database,
    row: &AssistantNotification,
    from: &[&str],
    attempt: Option<&str>,
    set: Document,
) -> AppResult<bool> {
    let mut filter = doc! {"_id": &row.id, "push.state": {"$in": from}};
    if let Some(attempt) = attempt {
        filter.insert("push.attempt", attempt);
    }
    Ok(db
        .collection::<Document>(feed_collection(&row.source))
        .update_one(filter, doc! {"$set": set})
        .await?
        .matched_count
        == 1)
}

async fn push_skip(db: &Database, row: &AssistantNotification, code: &str) -> AppResult<()> {
    push_transition(
        db,
        row,
        &["pending", "retrying"],
        None,
        doc! {"push.state": "skipped", "push.code": code},
    )
    .await
    .map(|_| ())
}

/// A row claimed for one send: the authoritative post-claim snapshot and
/// the attempt token every later barrier write must present.
#[derive(Clone, Debug)]
pub(crate) struct ClaimedPush {
    pub(crate) row: AssistantNotification,
    pub(crate) attempt: String,
    /// The barrier before the claim; an unsent claim returns to it exactly.
    pub(crate) prior: Option<PushState>,
}

pub(crate) enum Claim {
    Claimed(Box<ClaimedPush>),
    /// The row was settled inside the claim (seen, capped or exhausted).
    Skipped,
    /// Not due, already claimed by another replica, or gone.
    NotClaimed,
}

/// What a send attempt produced; `Unavailable` is a definite failure before
/// any provider call.
pub(crate) enum PushOutcome {
    Accepted,
    Refused(automation::Failure),
    Unavailable(&'static str),
    Unknown,
}

fn push_retry_window(first_attempt_at: DateTime<Utc>) -> DateTime<Utc> {
    first_attempt_at + Duration::minutes(PUSH_RETRY_WINDOW_MINUTES)
}

/// Claim one row for sending. The caller's snapshot only names the row: the
/// transaction re-reads it and decides from the current state, so a stale
/// snapshot can never send early. Due time, the attempt limit and the retry
/// window are enforced here; the erasure fence, the per-source slot, the
/// rolling hourly budget and the row's `sending` barrier commit together, so
/// neither a concurrent replica nor a concurrent erasure can double-send or
/// recreate budget records after a purge.
pub(crate) async fn claim_push(db: &Database, row: &AssistantNotification) -> AppResult<Claim> {
    let mut session = db.client().start_session().await?;
    let work_db = db.clone();
    let row_id = row.id.clone();
    let collection = db.collection::<AssistantNotification>(feed_collection(&row.source));
    session
        .start_transaction()
        .and_run2(async move |session| {
            let db = &work_db;
            let operation: AppResult<Claim> = async {
                let now = Utc::now();
                let attempt = Uuid::new_v4().to_string();
                // Due now: queued, or a retry whose time has come.
                let Some(current) = collection
                    .find_one(doc! {"_id": &row_id, "$or": [
                        {"push.state": "pending"},
                        {"push.state": "retrying", "push.retry_at": {"$lte": bson_date(now)}},
                    ]})
                    .session(&mut *session)
                    .await?
                else {
                    return Ok(Claim::NotClaimed);
                };
                crate::services::erasure_admission::fence_in_session(db, &current.user_id, session)
                    .await?;
                let rows = collection.clone_with_type::<Document>();
                let settle =
                    |set: Document| rows.update_one(doc! {"_id": &current.id}, doc! {"$set": set});
                if current.resolved_at.is_some() || !current.unread {
                    settle(doc! {"push.state": "skipped", "push.code": "already_seen"})
                        .session(&mut *session)
                        .await?;
                    return Ok(Claim::Skipped);
                }
                let push = current
                    .push
                    .clone()
                    .unwrap_or_else(|| push_state(&PushPlan::Pending, current.kind));
                let first_attempt_at = push.first_attempt_at.unwrap_or(now);
                if push.attempts >= PUSH_MAX_ATTEMPTS || now >= push_retry_window(first_attempt_at)
                {
                    settle(
                        doc! {"push.state": "failed", "push.code": "push_retries_exhausted",
                        "push.retry_at": bson::Bson::Null},
                    )
                    .session(&mut *session)
                    .await?;
                    return Ok(Claim::Skipped);
                }
                let previous_attempt = push.attempt.as_deref();
                // Per visible source (person, source type, source id), whatever the kinds.
                let slot = push_source_slot(&current);
                let cutoff = now - Duration::minutes(PUSH_SOURCE_INTERVAL_MINUTES);
                let taken = db
                    .collection::<Document>(PUSH_SOURCES)
                    .find_one(doc! {"_id": &slot})
                    .session(&mut *session)
                    .await?
                    .is_some_and(|existing| {
                        existing
                            .get_datetime("sent_at")
                            .is_ok_and(|at| at.to_chrono() > cutoff)
                            && existing.get_str("attempt").ok() != previous_attempt
                    });
                if taken {
                    settle(doc! {"push.state": "skipped", "push.code": "source_rate"})
                        .session(&mut *session)
                        .await?;
                    return Ok(Claim::Skipped);
                }
                // Rolling hour: reservations are timestamps kept on one document.
                let hour_ago = bson_date(now - Duration::hours(1));
                let budget = db
                    .collection::<Document>(PUSH_BUDGETS)
                    .find_one(doc! {"_id": &current.user_id})
                    .session(&mut *session)
                    .await?;
                let mut reservations: Vec<Document> = budget
                    .as_ref()
                    .and_then(|budget| budget.get_array("reservations").ok())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(bson::Bson::as_document)
                            .filter(|item| {
                                item.get_datetime("at").is_ok_and(|at| *at > hour_ago)
                                    && item.get_str("attempt").ok() != previous_attempt
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                if reservations.len() >= PUSH_HOURLY_LIMIT {
                    settle(doc! {"push.state": "skipped", "push.code": "hourly_limit"})
                        .session(&mut *session)
                        .await?;
                    return Ok(Claim::Skipped);
                }
                reservations.push(doc! {"at": bson_date(now), "attempt": &attempt});
                db.collection::<Document>(PUSH_BUDGETS)
                    .update_one(
                        doc! {"_id": &current.user_id},
                        doc! {"$set": {"reservations": reservations}},
                    )
                    .upsert(true)
                    .session(&mut *session)
                    .await?;
                db.collection::<Document>(PUSH_SOURCES)
                    .update_one(
                        doc! {"_id": &slot},
                        doc! {"$set": {"sent_at": bson_date(now), "user_id": &current.user_id,
                        "attempt": &attempt}},
                    )
                    .upsert(true)
                    .session(&mut *session)
                    .await?;
                let attempts = push.attempts + 1;
                settle(doc! {
                    "push.state": "sending", "push.attempt": &attempt,
                    "push.claimed_at": bson_date(now), "push.attempts": i64::from(attempts),
                    "push.first_attempt_at": bson_date(first_attempt_at),
                    "push.retry_at": bson::Bson::Null,
                })
                .session(&mut *session)
                .await?;
                let mut claimed = current;
                let prior = claimed.push.clone();
                claimed.push = Some(PushState {
                    state: "sending".into(),
                    kind: push.kind,
                    attempt: Some(attempt.clone()),
                    code: push.code,
                    attempts,
                    claimed_at: Some(now),
                    first_attempt_at: Some(first_attempt_at),
                    retry_at: None,
                    sent_at: push.sent_at,
                });
                Ok(Claim::Claimed(Box::new(ClaimedPush {
                    row: claimed,
                    attempt,
                    prior,
                })))
            }
            .await;
            transactions::transaction_result(operation)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

/// Give back the reservations of a definite non-send (never after an
/// accepted or ambiguous send), so the same row's retry is not throttled by
/// its own earlier attempt.
async fn release_reservations(db: &Database, claimed: &ClaimedPush) -> AppResult<()> {
    let row = &claimed.row;
    db.collection::<Document>(PUSH_SOURCES)
        .delete_one(doc! {
            "_id": push_source_slot(row),
            "attempt": &claimed.attempt,
        })
        .await?;
    db.collection::<Document>(PUSH_BUDGETS)
        .update_one(
            doc! {"_id": &row.user_id},
            doc! {"$pull": {"reservations": {"attempt": &claimed.attempt}}},
        )
        .await?;
    Ok(())
}

/// Give an unsent claim back: no provider call happened, so the barrier
/// returns to its exact pre-claim state under the attempt token (the attempt
/// is not consumed) and the slot and hourly reservations are released in
/// the same transaction, so no other sweep can claim or skip against the
/// old slot in between. The next sweep retries.
pub(crate) async fn requeue_claimed(db: &Database, claimed: &ClaimedPush) -> AppResult<()> {
    let prior = claimed
        .prior
        .clone()
        .unwrap_or_else(|| push_state(&PushPlan::Pending, push_kind(&claimed.row)));
    let prior = bson::to_bson(&prior)
        .map_err(|_| AppError::Internal("Notification serialization failed".into()))?;
    let mut session = db.client().start_session().await?;
    let work_db = db.clone();
    let claimed = claimed.clone();
    session
        .start_transaction()
        .and_run2(async move |session| {
            let db = &work_db;
            let operation: AppResult<()> = async {
                let row = &claimed.row;
                db.collection::<Document>(feed_collection(&row.source))
                    .update_one(
                        doc! {"_id": &row.id, "push.state": "sending",
                        "push.attempt": &claimed.attempt},
                        doc! {"$set": {"push": prior.clone()}},
                    )
                    .session(&mut *session)
                    .await?;
                db.collection::<Document>(PUSH_SOURCES)
                    .delete_one(doc! {
                        "_id": push_source_slot(row),
                        "attempt": &claimed.attempt,
                    })
                    .session(&mut *session)
                    .await?;
                db.collection::<Document>(PUSH_BUDGETS)
                    .update_one(
                        doc! {"_id": &row.user_id},
                        doc! {"$pull": {"reservations": {"attempt": &claimed.attempt}}},
                    )
                    .session(&mut *session)
                    .await?;
                Ok(())
            }
            .await;
            transactions::transaction_result(operation)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

/// Settle the claimed row after the provider answered. Attempts and the retry
/// window come from the claimed snapshot, never from an older read. Only a
/// conclusive retryable refusal retries, at least a minute apart, at most
/// [`PUSH_MAX_ATTEMPTS`] attempts, and never past the window after the first
/// attempt; ambiguous outcomes keep their reservations and are never resent.
pub(crate) async fn settle_push(
    db: &Database,
    claimed: &ClaimedPush,
    outcome: PushOutcome,
) -> AppResult<()> {
    let now = Utc::now();
    let push = claimed.row.push.as_ref();
    let attempts = push.map_or(1, |push| push.attempts);
    let first_attempt_at = push.and_then(|push| push.first_attempt_at).unwrap_or(now);
    let (set, release) = match outcome {
        PushOutcome::Accepted => (
            doc! {"push.state": "sent", "push.sent_at": bson_date(now)},
            false,
        ),
        PushOutcome::Refused(failure) => {
            let retry_at = failure
                .retry_after
                .map(|delay| now + Duration::seconds((delay as i64).max(PUSH_RETRY_MIN_SECONDS)));
            match retry_at.filter(|retry_at| {
                attempts < PUSH_MAX_ATTEMPTS && *retry_at <= push_retry_window(first_attempt_at)
            }) {
                Some(retry_at) => (
                    doc! {"push.state": "retrying", "push.code": failure.code,
                    "push.retry_at": bson_date(retry_at)},
                    true,
                ),
                None => (
                    doc! {"push.state": "failed", "push.code": if failure.retry_after.is_some() {
                        "push_retries_exhausted"
                    } else {
                        failure.code
                    }},
                    true,
                ),
            }
        }
        PushOutcome::Unavailable(code) => (doc! {"push.state": "failed", "push.code": code}, true),
        PushOutcome::Unknown => (
            doc! {"push.state": "unknown", "push.code": "push_delivery_unknown"},
            false,
        ),
    };
    push_transition(db, &claimed.row, &["sending"], Some(&claimed.attempt), set).await?;
    // A refusal or unavailability is a definite non-send: the reservations
    // return whether or not the barrier CAS still matched.
    if release {
        release_reservations(db, claimed).await?;
    }
    Ok(())
}

/// Delivery and decision expiry have their own interval. Slow push transport
/// cannot delay watches, execution recovery, or the shared assistant sweep.
pub fn spawn_worker(state: AppState, posts: &'static dyn super::guild::notices::Transport) {
    state.shutdown.clone().spawn_recurring(DbJob::Notifications, async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let Some(_work) = state.shutdown.tick(&mut interval).await else { break; };
            let (push, notices) = tokio::join!(
                sweep(&state),
                Box::pin(super::guild::notices::tick(&state, posts)),
            );
            if push.is_err() || notices.is_err() {
                tracing::warn!(target: "nyxid::assistant_notifications", "Notification worker deferred");
            }
        }
    });
}

/// Initialize or restore the lease singleton without changing a live lease.
async fn ensure_worker_state(db: &Database, name: &str) -> mongodb::error::Result<()> {
    let seeded = db
        .collection::<Document>(PUSH_WORKER_STATE)
        .update_one(
            doc! {"_id": name},
            doc! {"$setOnInsert": {"lease_until": bson::DateTime::from_millis(0)}},
        )
        .upsert(true)
        .await;
    match seeded {
        Ok(_) => Ok(()),
        // Another replica may win the initial singleton insert. No other
        // duplicate is possible: this collection has only its _id index.
        Err(error) if super::service_pool_service::is_duplicate_key(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

/// One replica prepares a batch at a time. The database clock owns the lease;
/// its 45s lifetime exceeds the worker's hard 30s deadline. Row attempt tokens
/// remain authoritative even after a crash or a lease handover.
async fn acquire_worker(db: &Database, name: &str, token: &str) -> AppResult<bool> {
    // Restores and partially completed startup must not silently disable pushes.
    ensure_worker_state(db, name).await?;
    Ok(db
        .collection::<Document>(PUSH_WORKER_STATE)
        .find_one_and_update(
            doc! {"_id": name, "$expr": {"$lte": ["$lease_until", "$$NOW"]}},
            vec![
                doc! {"$set": {"token": &token, "lease_until": {"$dateAdd": {
                "startDate": "$$NOW", "unit": "second", "amount": PUSH_WORKER_LEASE_SECONDS}}}},
            ],
        )
        .return_document(ReturnDocument::After)
        .await?
        .is_some())
}

/// Resolve timed-out decision rows and send queued pushes with the real transport.
pub async fn sweep(state: &AppState) -> AppResult<()> {
    sweep_with(state, |user, title, body, data| async move {
        send_push(state, &user, &title, &body, data).await
    })
    .await
}

async fn send_push(
    state: &AppState,
    user_id: &str,
    title: &str,
    body: &str,
    data: HashMap<String, String>,
) -> Result<automation::Outcome, &'static str> {
    let channel = match automation::prepare(
        &state.db,
        &state.config,
        state.fcm_auth.is_some(),
        state.apns_auth.is_some(),
        user_id,
    )
    .await
    {
        Ok(Ok(channel)) => channel,
        Ok(Err(failure)) => return Err(failure.code),
        Err(_) => return Err("push_not_set_up"),
    };
    Ok(automation::send_data(
        &state.db,
        &state.config,
        &state.http_client,
        state.fcm_auth.as_deref(),
        state.apns_auth.as_deref(),
        &channel,
        title,
        body,
        data,
    )
    .await)
}

/// The kind a row is pushed as: the creating kind frozen on the barrier,
/// whatever a later coalesce relabelled the row to.
fn push_kind(row: &AssistantNotification) -> NotificationKind {
    row.push
        .as_ref()
        .and_then(|push| push.kind)
        .unwrap_or(row.kind)
}

/// Keep the first failure of a batch for the caller; the sweep goes on.
fn note(first_error: &mut Option<AppError>, result: AppResult<()>) {
    if let Err(error) = result {
        first_error.get_or_insert(error);
    }
}

/// The sweep with an injectable sender: `Err(code)` is a definite
/// availability failure before any send.
///
/// Order per sweep: cheap snapshot checks settle rows that need no claim
/// (seen, feed off, preference off: the frozen push kind never changes);
/// then local and workspace lookups run independently per person. A leased worker
/// runs at most four row futures, each taking its `sending` barrier immediately
/// before its own provider call within the sweep deadline, so
/// a claim never waits behind other sends and an unsent row can never age
/// into the ambiguity window. A failure before a claim leaves the row due
/// for the next sweep; one person's failure never blocks another's rows.
pub async fn sweep_with<F, Fut>(state: &AppState, send: F) -> AppResult<()>
where
    F: Fn(String, String, String, HashMap<String, String>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<automation::Outcome, &'static str>> + Send,
{
    sweep_with_concurrency(state, PUSH_CONCURRENCY, send).await
}

async fn sweep_with_concurrency<F, Fut>(
    state: &AppState,
    concurrency: usize,
    send: F,
) -> AppResult<()>
where
    F: Fn(String, String, String, HashMap<String, String>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<automation::Outcome, &'static str>> + Send,
{
    let Some(_work) = state.shutdown.background() else {
        return Ok(());
    };
    with_worker_lease(
        &state.db,
        "push",
        PUSH_WORKER_TIMEOUT,
        sweep_batch(state, concurrency, send).boxed(),
    )
    .await
}

/// Keep the lease token outside the timed future, so cancellation during
/// acquisition or delivery can always release our lease without touching a successor.
pub(super) async fn with_worker_lease<F>(
    db: &Database,
    name: &str,
    timeout: std::time::Duration,
    work: F,
) -> AppResult<()>
where
    F: std::future::Future<Output = AppResult<()>>,
{
    let token = Uuid::new_v4().to_string();
    let release = super::shutdown::process().register_release(super::shutdown::Release {
        safe_after_stop: true,
        db: db.clone(), collection: PUSH_WORKER_STATE,
        filter: doc! {"_id": name, "token": &token},
        update: doc! {"$set": {"lease_until": bson::DateTime::from_millis(0)}, "$unset": {"token": ""}},
    });
    let mut acquired = None;
    let result = match tokio::time::timeout(timeout, async {
        let owns_lease = acquire_worker(db, name, &token).await?;
        acquired = Some(owns_lease);
        if owns_lease { work.await } else { Ok(()) }
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err(AppError::Internal(
            "Notification worker deadline reached".into(),
        )),
    };
    if acquired == Some(false) {
        release.completed();
        return result;
    }
    // Cleanup also runs when acquisition was cancelled with an unknown commit.
    // A successor immediately sees sending rows, whose attempt barriers still
    // prevent replay. Cleanup gets a separate bounded allowance.
    let released = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        db.collection::<Document>(PUSH_WORKER_STATE).update_one(
            doc! {"_id": name, "token": &token},
            doc! {"$set": {"lease_until": bson::DateTime::from_millis(0)}, "$unset": {"token": ""}},
        ).await
    })
    .await;
    let released = match released {
        Ok(result) => result.map(|_| ()).map_err(AppError::from),
        Err(_) => Err(AppError::Internal(
            "Notification worker lease release timed out".into(),
        )),
    };
    if released.is_err() {
        tracing::warn!(target: "nyxid::assistant_notifications",
            "Notification worker lease release failed; expiry remains the recovery path");
    }
    if released.is_ok() {
        release.completed();
    }
    result?;
    released
}

async fn due_pushes(db: &Database, now: DateTime<Utc>) -> AppResult<Vec<AssistantNotification>> {
    let mut pending: Vec<AssistantNotification> = Vec::new();
    for collection in [
        db.collection::<AssistantNotification>(COLLECTION_NAME),
        db.collection::<AssistantNotification>(GUEST_NOTIFICATIONS),
        db.collection::<AssistantNotification>(super::assistant_service_execution::COLLECTION),
    ] {
        let mut scope = doc! {};
        if collection.name() == super::assistant_service_execution::COLLECTION {
            scope.insert("source.type", "workspace_ask");
        }
        // A claim older than the window is ambiguous and never resent.
        collection
            .update_many(
                doc! {"$and":[scope.clone(),{"push.state": "sending", "push.claimed_at": {"$lte": bson_date(now - Duration::minutes(PUSH_SENDING_STALE_MINUTES))}}]},
                doc! {"$set": {"push.state": "unknown", "push.code": "push_delivery_unknown"}},
            )
            .await?;
        let rows: Vec<AssistantNotification> = collection
            .find(doc! {"$and":[scope,{"$or": [
                {"push.state": "pending"},
                {"push.state": "retrying", "push.retry_at": {"$lte": bson_date(now)}},
            ]}]})
            .sort(doc! {"created_at": 1})
            .limit(PUSH_BATCH)
            .await?
            .try_collect()
            .await?;
        pending.extend(rows);
    }
    // Share the batch when both queues are full. A backlog of slow
    // workspaces must not displace every local recipient on each sweep.
    pending.sort_by_key(|row| row.created_at);
    let (remote, mut local): (Vec<_>, Vec<_>) = pending
        .into_iter()
        .partition(|row| row.source.source_type == SourceType::WorkspaceAsk);
    let limit = PUSH_BATCH as usize;
    local.truncate(limit - remote.len().min(limit / 2));
    local.extend(remote.into_iter().take(limit - local.len()));
    Ok(local)
}

async fn sweep_batch<F, Fut>(state: &AppState, concurrency: usize, send: F) -> AppResult<()>
where
    F: Fn(String, String, String, HashMap<String, String>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<automation::Outcome, &'static str>> + Send,
{
    let deadline = tokio::time::Instant::now() + PUSH_SWEEP_TIMEOUT;
    let db = &state.db;
    let now = Utc::now();
    db.collection::<Document>(COLLECTION_NAME)
        .update_many(
            doc! {fields::KIND: NotificationKind::NeedsDecision.as_str(),
            "resolved_at": bson::Bson::Null, "card_expires_at": {"$lte": bson_date(now)}},
            resolution_update(now, "expired"),
        )
        .await?;
    let pending = due_pushes(db, now).boxed().await?;
    let mut flags: HashMap<String, bool> = HashMap::new();
    let mut preferences: HashMap<String, NotificationPushPreferences> = HashMap::new();
    type BatchKey = (String, Option<String>);
    let mut due: Vec<(BatchKey, Vec<AssistantNotification>)> = Vec::new();
    let mut first_error: Option<AppError> = None;
    for row in pending {
        // Snapshot checks that need no claim; the claim re-reads the row
        // and enforces seen/limit/cap gates authoritatively.
        // A failed cheap skip leaves the row due; it is recorded, not fatal.
        if row.resolved_at.is_some() || !row.unread {
            note(&mut first_error, push_skip(db, &row, "already_seen").await);
            continue;
        }
        let user = row.user_id.clone();
        let enabled = match flags.get(&user) {
            Some(value) => *value,
            None => match self::enabled(db, &user).await {
                Ok(value) => {
                    flags.insert(user.clone(), value);
                    value
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            },
        };
        if !enabled {
            note(&mut first_error, push_skip(db, &row, "flag_off").await);
            continue;
        }
        let preference = match preferences.get(&user) {
            Some(value) => *value,
            None => match crate::services::assistant_settings_service::get(db, &user).await {
                Ok(settings) => {
                    let value = settings.notifications.push;
                    preferences.insert(user.clone(), value);
                    value
                }
                Err(error) => {
                    // Nothing is claimed: this person's rows stay due.
                    tracing::warn!(
                        target: "nyxid::assistant_notifications",
                        user_id = %user, "Notification push preferences unavailable"
                    );
                    first_error.get_or_insert(error);
                    continue;
                }
            },
        };
        if !push_preferred(&preference, push_kind(&row)) {
            note(
                &mut first_error,
                push_skip(db, &row, "preference_off").await,
            );
            continue;
        }
        // Each workspace owns its preparation deadline, even for the same person.
        let workspace =
            (row.source.source_type == SourceType::WorkspaceAsk).then(|| row.source.id.clone());
        let batch = (user, workspace);
        match due.iter().position(|(key, _)| *key == batch) {
            Some(index) => due[index].1.push(row),
            None => due.push((batch, vec![row])),
        }
    }
    // Local batches enter first. Deliver ready rows while other recipients
    // are still preparing, with one shared limit for provider calls.
    let ready = futures::stream::iter(due.into_iter().map(|((user, workspace), rows)| {
        prepare_batch(state, user, workspace.is_some(), rows, deadline)
    }))
    .flatten_unordered(PUSH_CONCURRENCY);
    let send = &send;
    let mut deliveries = ready
        .map(|item| async move {
            let (row, built) = item?;
            deliver_one(state, send, row, built, deadline).await
        })
        .buffer_unordered(concurrency);
    while let Some(result) = deliveries.next().await {
        note(&mut first_error, result);
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

type Prepared = (AssistantNotification, NotificationItem);

fn prepare_batch(
    state: &AppState,
    user: String,
    workspace: bool,
    rows: Vec<AssistantNotification>,
    deadline: tokio::time::Instant,
) -> futures::stream::BoxStream<'_, AppResult<Prepared>> {
    Box::pin(async_stream::try_stream! {
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        if !workspace {
            for pair in prepare_local(state, &user, rows).boxed().await? {
                yield pair;
            }
            return;
        }
        let until = deadline.min(tokio::time::Instant::now() + PUSH_SEND_TIMEOUT);
        let mut done = vec![false; rows.len()];
        let mut previews = super::guild::notices::push_previews(state, &rows, until);
        while let Some((index, view)) = previews.next().await {
            done[index] = true;
            let row = &rows[index];
            if let Some(view) = view {
                yield (row.clone(), workspace_item(row, view));
            } else {
                push_skip(&state.db, row, "source_unavailable").await?;
            }
        }
        for (row, finished) in rows.iter().zip(done) {
            if finished {
                continue;
            }
            if Utc::now() < push_retry_window(row.created_at) {
                push_transition(&state.db, row, &["pending", "retrying"], None, doc! {
                    "push.state":"retrying",
                    "push.retry_at":bson_date(Utc::now() + Duration::seconds(PUSH_RETRY_MIN_SECONDS))
                }).await?;
            } else {
                push_skip(&state.db, row, "source_unavailable").await?;
            }
        }
    })
}

async fn prepare_local(
    state: &AppState,
    user: &str,
    rows: Vec<AssistantNotification>,
) -> AppResult<Vec<Prepared>> {
    let view_of = |row: &AssistantNotification| {
        let mut view = row.clone();
        // Group mentions and replies share the same source ACL and shape, so
        // the creating kind can retain its mention title. Saved conversations
        // must use the latest kind: an older chat kind cannot invent missing
        // channel refs, and an older agent kind cannot bypass a live chat ACL.
        if row.source.group_id.is_some() {
            view.kind = push_kind(row);
        }
        view
    };
    let items = resolve_items(state, user, rows.iter().map(view_of).collect()).await?;
    let mut prepared: HashMap<String, NotificationItem> = items
        .into_iter()
        .map(|item| (item.id.clone(), item))
        .collect();
    let mut ready = Vec::new();
    for row in rows {
        let Some(built) = prepared.remove(&row.id) else {
            push_skip(&state.db, &row, "source_unavailable").await?;
            continue;
        };
        ready.push((row, built));
    }
    Ok(ready)
}

/// Only this future's provider call follows its claim. At most four such
/// futures are polled concurrently; later rows keep their pending barriers.
async fn deliver_one<F, Fut>(
    state: &AppState,
    send: &F,
    row: AssistantNotification,
    built: NotificationItem,
    deadline: tokio::time::Instant,
) -> AppResult<()>
where
    F: Fn(String, String, String, HashMap<String, String>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<automation::Outcome, &'static str>> + Send,
{
    if tokio::time::Instant::now() >= deadline {
        return Ok(());
    }
    let db = &state.db;
    // The barrier is taken immediately before the provider call.
    let claimed = match claim_push(db, &row).boxed().await? {
        Claim::Claimed(claimed) => *claimed,
        Claim::Skipped | Claim::NotClaimed => return Ok(()),
    };
    if claimed.row.source_key != row.source_key || claimed.row.user_id != row.user_id {
        // Impossible under coalescing (identity is fixed at insert), so
        // the prepared payload is not this row's: give the claim back.
        requeue_claimed(db, &claimed).await?;
        return Ok(());
    }
    if (claimed.row.updated_at != row.updated_at || claimed.row.count != row.count)
        && Utc::now() - row.created_at < Duration::minutes(PUSH_REQUEUE_GRACE_MINUTES)
    {
        // Coalesced since preparation while young: give the claim back so
        // the next sweep pushes the newer preview. Past the grace the
        // prepared preview is sent: a push is a snapshot of the activity
        // at preparation (ACL-checked then), not a promise of the very
        // latest body, and a busy source must not starve its own push.
        requeue_claimed(db, &claimed).await?;
        return Ok(());
    }
    if tokio::time::Instant::now() >= deadline {
        requeue_claimed(db, &claimed).await?;
        return Ok(());
    }
    let kind = push_kind(&claimed.row);
    // `type` is the closed kind: mobile refreshes the matching view on receipt.
    let mut data = HashMap::from([
        ("type".to_owned(), kind.as_str().to_owned()),
        ("kind".to_owned(), kind.as_str().to_owned()),
        ("notification_id".to_owned(), claimed.row.id.clone()),
        ("deeplink".to_owned(), built.url.clone()),
    ]);
    if let (Some(trigger_id), Some(run_id)) = (&built.source.trigger_id, &built.source.run_id) {
        data.insert("trigger_id".to_owned(), trigger_id.clone());
        data.insert("run_id".to_owned(), run_id.clone());
    }
    if let Some(conversation) = claimed.row.source.conversation_id.as_ref() {
        data.insert("conversation_id".to_owned(), conversation.clone());
    }
    let body = if built.preview.is_empty() {
        built.title.clone()
    } else {
        built.preview.clone()
    };
    let outcome = match tokio::time::timeout_at(
        deadline.min(tokio::time::Instant::now() + PUSH_SEND_TIMEOUT),
        send(row.user_id.clone(), built.title.clone(), body, data),
    )
    .await
    {
        Ok(Ok(automation::Outcome::Accepted)) => PushOutcome::Accepted,
        Ok(Ok(automation::Outcome::Refused(failure))) => PushOutcome::Refused(failure),
        Ok(Err(code)) => PushOutcome::Unavailable(code),
        Ok(Ok(automation::Outcome::Unknown)) | Err(_) => PushOutcome::Unknown,
    };
    settle_push(db, &claimed, outcome).await?;
    tracing::debug!(
        target: "nyxid::assistant_notifications",
        notification_id = %claimed.row.id, kind = kind.as_str(), "Notification push settled"
    );
    Ok(())
}

#[cfg(test)]
#[path = "assistant_notification_service_tests.rs"]
mod tests;

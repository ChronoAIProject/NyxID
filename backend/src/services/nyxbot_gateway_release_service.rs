//! Durable, exact-identity gateway retirement. Never retries channel creation.
use super::{api_key_mutation_service as transactions, nyxbot_gateway_service as gateway};
use crate::services::job_health::mongo::DbJob;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        api_key::{ApiKey, COLLECTION_NAME as KEYS},
        nyxbot_channel::{COLLECTION_NAME as CHANNELS, NyxbotChannel},
        nyxbot_gateway_release::{
            COLLECTION_NAME as RELEASES, NyxbotGatewayRelease as Release, RECONCILE_ID,
            ReleaseReason, ReleaseReconcileCursor, ReleaseState,
        },
    },
};
use chrono::{Duration, Utc};
use futures::{StreamExt, TryStreamExt};
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{self, Document, doc},
    options::{IndexOptions, ReturnDocument},
};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "nyxbot_gateway_release_recovery.rs"]
mod recovery;
use recovery::Answer;
#[path = "nyxbot_telegram_setup_recovery.rs"]
mod telegram_setup;
use telegram_setup::known_provider_setup_failure;
pub(crate) use telegram_setup::preflight as telegram_setup_preflight;

pub(crate) use recovery::reason as diagnostic_reason;

const MIGRATIONS: &str = "schema_migrations";
/// Shared by the provisional deadline and stale transport-move selection.
pub(crate) const SETUP_MINUTES: i64 = 30;
pub(crate) const ACCEPTED_RELEASE_RESOLUTIONS: &[&str] = &[
    "released",
    "missing",
    "cancelled",
    "not_created",
    "confirmed_missing",
];

pub(crate) fn accepted_resolutions_bson() -> bson::Bson {
    bson::Bson::Array(
        ACCEPTED_RELEASE_RESOLUTIONS
            .iter()
            .map(|value| bson::Bson::String((*value).to_owned()))
            .collect(),
    )
}

pub(crate) fn is_accepted_resolution(value: Option<&str>) -> bool {
    value.is_some_and(|value| ACCEPTED_RELEASE_RESOLUTIONS.contains(&value))
}
const UNCERTAIN_HOURS: i64 = 24;
const BINDING_REPAIR_WINDOW_MINUTES: i64 = 15;
const BINDING_REPAIR_REFUSED_HOURS: i64 = 6;
const BINDING_REPAIR_BATCH: i64 = 8;
/// #2288 merged 2026-11-06 14:34 UTC and went live after that build. The
/// audit log has no `nyxbot_channel_org_access_lost` event after
/// 2026-11-06 08:58:06 UTC. A conservative cutover excludes a wrongful
/// retirement between merge and rollout; production has none.
pub(crate) const ORG_RESTORE_CUTOVER: i64 = 1_793_975_640_000;
/// Increment when the qualification rule changes; a parked row from an older
/// rule is reconsidered once by the newer binary.
pub(crate) const ORG_RESTORE_RULE_VERSION: i32 = 2;
const ORG_RESTORE_LEASE_SECONDS: i64 = 120;
const ORG_RESTORE_RETRY_CAP_DAYS: i64 = 3650;

fn conflict() -> AppError {
    AppError::Conflict("Gateway lifecycle changed; reload and retry".into())
}
fn canonical(platform: &str) -> &str {
    if platform == "telegram-new" {
        "telegram"
    } else {
        platform
    }
}
fn bot_owner(row: &NyxbotChannel) -> &str {
    row.bot_owner_id.as_deref().unwrap_or(&row.user_id)
}
fn valid_channel_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn encoded(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub(crate) async fn ensure_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    for keys in [
        doc! {"state":1,"next_attempt_at":1,"lease_until":1,"_id":1},
        // Recovery filters platform/guard/state/resolution before examining due
        // timestamps; settled successes are excluded by the resolution bounds.
        doc! {"platform":1,"native_drain_for":1,"state":1,"resolution":1,"next_attempt_at":1,"_id":1},
        doc! {"state":1,"provisional_expires_at":1,"_id":1},
        doc! {"state":1,"native_checked_at":1},
        doc! {"channel_id":1,"state":1},
        doc! {"channel_bot_id":1,"state":1},
        doc! {"agent_api_key_id":1,"binding_id":1},
    ] {
        db.collection::<Release>(RELEASES)
            .create_index(IndexModel::builder().keys(keys).build())
            .await?;
    }
    for field in ["record_id", "gateway_channel_id"] {
        db.collection::<Release>(RELEASES)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"gateway_service_id":1,"owner_user_id":1,field:1})
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! {field:{"$type":"string"}})
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    db.collection::<Document>(CHANNELS).create_index(IndexModel::builder()
        .keys(doc! {"platform":1,"status":1,"transport":1,"gateway_repair_checked_at":1,"_id":1})
        .options(IndexOptions::builder().name("discord_setup_repair".to_owned()).build()).build()).await?;
    db.collection::<Document>(CHANNELS).create_index(IndexModel::builder().keys(doc! {"_id":1,"status":1})
        .options(IndexOptions::builder().name("gateway_release_reconcile".to_owned()).partial_filter_expression(
            doc! {"$or":[{"gateway_channel_id":{"$type":"string"}},{"gateway_record_id":{"$type":"string"}}]}).build()).build()).await?;
    db.collection::<Document>(CHANNELS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"status":1,"transport":1,"gateway_binding_repair_checked_at":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .name("gateway_binding_repair".to_owned())
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(CHANNELS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"channel_bot_id": 1, "created_at": -1, "_id": -1})
                .options(
                    IndexOptions::builder()
                        .name("nyxbot_health_latest".to_owned())
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(CHANNELS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "status": 1,
                    "last_error": 1,
                    "org_restore_next_attempt_at": 1,
                    "_id": 1,
                })
                .options(
                    IndexOptions::builder()
                        .name("org_access_restore_candidates".to_owned())
                        .partial_filter_expression(doc! {
                            "status": "failed",
                            "last_error": "org_access_lost",
                            "org_specialist.version": 1,
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

pub(crate) async fn audit(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    event: &str,
    data: Value,
) -> AppResult<()> {
    if owner == "system" {
        let key = super::audit_service::audit_chain_hmac_key()
            .ok_or_else(|| AppError::Internal("Audit authority unavailable".into()))?;
        return super::audit_service::log_system_event_in_session(db, session, key, event, data)
            .await;
    }
    super::audit_service::log_actor_event_in_transaction(
        db,
        session,
        &super::audit_service::AuditActor {
            user_id: owner.into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        event,
        data,
    )
    .await
}

async fn new_release(
    state: &AppState,
    row: &NyxbotChannel,
    record_id: Option<String>,
) -> AppResult<Release> {
    let service = super::assistant_service::resolve_admin_service_by_slug(&state.db, "cmaeg")
        .await
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    let base = service.base_url.trim_end_matches('/').to_owned();
    let parsed = url::Url::parse(&base).map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    let local = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(parsed.scheme() == "https" || (local && parsed.scheme() == "http"))
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(AppError::OAuthAuthorityUnavailable);
    }
    let now = Utc::now();
    Ok(Release {
        gateway_source: row.gateway_source.clone(),
        id: record_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        schema_version: 1,
        owner_user_id: row.user_id.clone(),
        channel_id: row.id.clone(),
        channel_bot_id: row.channel_bot_id.clone(),
        bot_owner_id: bot_owner(row).into(),
        platform: canonical(&row.platform).into(),
        gateway_service_id: service.id,
        gateway_base_url: base,
        creator_issuer: state.config.jwt_issuer.clone(),
        record_id,
        gateway_channel_id: None,
        binding_id: String::new(),
        agent_api_key_id: row.agent_api_key_id.clone().unwrap_or_default(),
        route_api_key_id: row.route_api_key_id.clone(),
        expected_version: None,
        state: ReleaseState::Provisional,
        reason: ReleaseReason::Setup,
        dispatch_started_at: None,
        create_provider_refused: false,
        provisional_expires_at: Some(now + Duration::minutes(SETUP_MINUTES)),
        due_at: None,
        next_attempt_at: None,
        attempt_count: 0,
        claim_id: None,
        lease_until: None,
        revision: 0,
        last_error: None,
        review_reason: None,
        last_gateway_answer: None,
        failure_audit: None,
        observed_version: None,
        resolution: None,
        reviewed_by: None,
        settled_at: None,
        created_at: now,
        updated_at: now,
    })
}

/// Reserve the deterministic provider identity before any dispatch. The fence
/// includes the dedicated keys so an older setup cannot attach to a new attempt.
pub(crate) async fn reserve(
    state: &AppState,
    row: &NyxbotChannel,
    fence: Document,
) -> AppResult<Release> {
    let record = Uuid::new_v4();
    let mut release = new_release(state, row, Some(record.to_string())).await?;
    release.binding_id = format!("bnd_{}", record.simple());
    let db = state.db.clone();
    let native_source = row.gateway_source.is_some();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            let mut fence=fence.clone(); fence.insert("gateway_setup_release_id",bson::Bson::Null);
            if db.collection::<Document>(CHANNELS).update_one(fence,doc! {"$inc":{"execution_policy_revision":1_i64},"$set":{"gateway_setup_release_id":&release.id,"binding_id":&release.binding_id}})
                .session(&mut *session).await?.matched_count!=1 {return Err(conflict());}
            db.collection::<Release>(RELEASES).insert_one(&release).session(&mut *session).await?;
            if native_source {
                // Old ingress readers also block on this known unresolved
                // release state. Old cleanup workers never claim review rows.
                let mut guard = release.clone();
                guard.id = Uuid::new_v4().to_string();
                guard.record_id = None;
                guard.gateway_channel_id = None;
                guard.state = ReleaseState::ReviewRequired;
                guard.provisional_expires_at = None;
                guard.agent_api_key_id.clear();
                guard.route_api_key_id.clear();
                guard.binding_id.clear();
                guard.last_error = Some("native_source_draining".into());
                let mut guard = bson::to_document(&guard).map_err(|_|conflict())?;
                guard.insert("native_drain_for", &release.id);
                guard.insert("native_binding_id", &release.binding_id);
                db.collection::<Document>(RELEASES).insert_one(guard).session(&mut *session).await?;
            }
            Ok(release.clone())
        }).await; transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)
}

fn setup_fence(release: &Release) -> Document {
    doc! {"_id":&release.id,"state":"provisional","$expr":{"$gt":["$provisional_expires_at","$$NOW"]}}
}

pub(crate) async fn dispatch(db: &Database, release: &Release) -> AppResult<()> {
    if release.platform == "discord" {
        super::discord_gateway::transport::wait_relay_stopped(db, &release.channel_bot_id).await?;
    }
    let mut filter = setup_fence(release);
    filter.insert("dispatch_started_at", bson::Bson::Null);
    if db
        .collection::<Document>(RELEASES)
        .update_one(
            filter,
            vec![
                doc! {"$set":{"dispatch_started_at":"$$NOW","updated_at":"$$NOW"}},
                doc! {"$unset":"claim_id"},
            ],
        )
        .await?
        .matched_count
        != 1
    {
        return Err(conflict());
    }
    Ok(())
}

/// Only the caller holding the actual terminal CREATE response records this.
/// Historical row error codes cannot establish the remote outcome.
pub(crate) async fn record_provider_refusal(
    db: &Database,
    row: &NyxbotChannel,
    release_id: &str,
) -> AppResult<()> {
    db.collection::<Document>(RELEASES)
        .update_one(
            doc! {
                "_id":release_id,"record_id":release_id,"channel_id":&row.id,
                "owner_user_id":&row.user_id,"platform":"telegram","state":"provisional",
                "gateway_channel_id":bson::Bson::Null,"dispatch_started_at":{"$type":"date"},
                "$expr":{"$gt":["$provisional_expires_at","$$NOW"]},
            },
            doc! {"$set":{"create_provider_refused":true}},
        )
        .await?;
    // Losing the setup fence records no evidence. Keep the actual terminal
    // refusal truthful; the retired/expired obligation remains conservative.
    Ok(())
}

/// Acknowledged identities and versions are persisted before another effect.
pub(crate) async fn record_ack(
    db: &Database,
    release: &Release,
    channel: &str,
    version: i64,
) -> AppResult<()> {
    if version <= 0 || channel.is_empty() {
        return Err(conflict());
    }
    let mut filter = setup_fence(release);
    filter.insert(
        "$or",
        bson::to_bson(&[
            doc! {"gateway_channel_id":bson::Bson::Null},
            doc! {"gateway_channel_id":channel},
        ])
        .map_err(|_| conflict())?,
    );
    if db.collection::<Document>(RELEASES).update_one(filter,doc! {"$set":{"gateway_channel_id":channel,"expected_version":version,"updated_at":bson::DateTime::now()},"$inc":{"revision":1_i64}})
        .await?.matched_count!=1 {return Err(conflict());}
    Ok(())
}

pub(crate) fn validate_create(
    release: &Release,
    value: &Value,
) -> AppResult<(String, String, i64)> {
    let channel = value["channel_id"]
        .as_str()
        .filter(|v| valid_channel_id(v))
        .ok_or_else(conflict)?;
    let callback = value["endpoints"]["nyxid_callback_url"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(conflict)?;
    let version = value["version"]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or_else(conflict)?;
    if value["record_id"].as_str() != release.record_id.as_deref()
        || value["provider"]["slug"] != "nyxbot"
        || value["provider"]["binding_id"] != release.binding_id
    {
        return Err(conflict());
    }
    // The callback is a credential destination too; require the captured origin.
    let base = url::Url::parse(&release.gateway_base_url).map_err(|_| conflict())?;
    let target = url::Url::parse(callback).map_err(|_| conflict())?;
    if base.origin() != target.origin()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.fragment().is_some()
    {
        return Err(conflict());
    }
    Ok((channel.into(), callback.into(), version))
}

pub(crate) async fn adopt_in_session(
    db: &Database,
    row: &NyxbotChannel,
    session: &mut ClientSession,
) -> AppResult<()> {
    let Some(id) = row.gateway_setup_release_id.as_deref() else {
        if row.transport == "gateway" {
            return Err(conflict());
        }
        return Ok(());
    };
    let filter = doc! {"_id":id,"channel_id":&row.id,"state":"provisional","gateway_channel_id":&row.gateway_channel_id,
    "expected_version":row.gateway_version,"agent_api_key_id":&row.agent_api_key_id,"route_api_key_id":&row.route_api_key_id,
    "$expr":{"$gt":["$provisional_expires_at","$$NOW"]}};
    if row.gateway_channel_id.is_none()
        || row.gateway_version.is_none_or(|v| v <= 0)
        || db
            .collection::<Release>(RELEASES)
            .delete_one(filter)
            .session(&mut *session)
            .await?
            .deleted_count
            != 1
    {
        return Err(conflict());
    }
    if row.platform == "discord" {
        if row.gateway_source.is_some() {
            db.collection::<Document>(CHANNELS).update_one(doc! {"_id":&row.id,"binding_id":&row.binding_id},
                doc! {"$set":{"gateway_intake":{"binding_id":&row.binding_id,"handed_over_at":bson::DateTime::now(),"last_inbound_at":bson::Bson::Null},
                    "delivery_status":"unconfirmed","delivery_error":"discord_native_intake_unconfirmed"}}).session(&mut *session).await?;
            // Clear any stale NyxID relay discord_gateway_* failure reason once
            // native intake owns the bot; preserve unrelated failures.
            db.collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
                .update_one(
                    doc! {
                        "_id": &row.channel_bot_id,
                        "diagnostics.failure_reason": doc! {"$regex": "^discord_gateway_"},
                    },
                    doc! {"$set": {"diagnostics.failure_reason": bson::Bson::Null}},
                )
                .session(&mut *session)
                .await?;
        }
        super::discord_gateway::transport::retire_resume(db, &row.channel_bot_id, session).await?;
    }
    Ok(())
}

async fn release_audit(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    event: &str,
    metadata: Value,
    defer_audit: bool,
) -> AppResult<()> {
    if !defer_audit {
        return audit(db, session, owner, event, metadata).await;
    }
    let actor = super::audit_service::AuditActor {
        user_id: owner.into(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let intent =
        super::audit_service::required::intent_preserving_actor(&actor, event, Some(metadata))?;
    super::security_effect_service::enqueue_in_session(db, session, &[intent]).await
}

async fn queue(
    db: &Database,
    release: &Release,
    reason: ReleaseReason,
    session: &mut ClientSession,
    defer_audit: bool,
) -> AppResult<()> {
    if release.state != ReleaseState::Provisional {
        return Ok(());
    }
    let state = if release.dispatch_started_at.is_none() {
        "settled"
    } else {
        "due"
    };
    let mut set = doc! {"state":state,"reason":bson::to_bson(&reason).map_err(|_| conflict())?,"due_at":bson::DateTime::now(),
    "next_attempt_at":bson::DateTime::now(),"claim_id":bson::Bson::Null,"lease_until":bson::Bson::Null,"updated_at":bson::DateTime::now()};
    if state == "settled" {
        set.insert("resolution", "cancelled");
        set.insert("settled_at", bson::DateTime::now());
    }
    if db
        .collection::<Document>(RELEASES)
        .update_one(
            doc! {"_id":&release.id,"state":"provisional","revision":release.revision},
            doc! {"$set":set,"$inc":{"revision":1_i64}},
        )
        .session(&mut *session)
        .await?
        .matched_count
        != 1
    {
        return Err(conflict());
    }
    release_audit(
        db,
        session,
        &release.owner_user_id,
        if state == "settled" {
            "nyxbot_gateway_release_settled"
        } else {
            "nyxbot_gateway_release_queued"
        },
        json!({"obligation_id":release.id,"channel_id":release.channel_id,"reason":reason}),
        defer_audit,
    )
    .await
}

/// Capture current identity before its local references are removed. Pending
/// attempts already have their own immutable reservation.
pub(crate) async fn retire_in_session(
    state: &AppState,
    row: &NyxbotChannel,
    reason: ReleaseReason,
    session: &mut ClientSession,
) -> AppResult<Vec<String>> {
    retire_with_audit(state, row, reason, session, false).await
}

pub(crate) async fn retire_for_transfer(
    state: &AppState,
    row: &NyxbotChannel,
    session: &mut ClientSession,
) -> AppResult<Vec<String>> {
    retire_with_audit(state, row, ReleaseReason::Disconnect, session, true).await
}

async fn retire_with_audit(
    state: &AppState,
    row: &NyxbotChannel,
    reason: ReleaseReason,
    session: &mut ClientSession,
    defer_audit: bool,
) -> AppResult<Vec<String>> {
    let db = &state.db;
    let mut ids = Vec::new();
    if let Some(id) = row.gateway_setup_release_id.as_deref() {
        let pending = db
            .collection::<Release>(RELEASES)
            .find_one(doc! {"_id":id,"channel_id":&row.id})
            .session(&mut *session)
            .await?
            .ok_or_else(conflict)?;
        queue(db, &pending, reason, session, defer_audit).await?;
        ids.push(id.into());
    }
    if row.gateway_channel_id.is_none() && row.gateway_record_id.is_none() {
        return Ok(ids);
    }
    if conversion_owns(db, row, session).await? {
        return Ok(ids);
    }
    let mut identity = identity_filter(row);
    identity.insert("channel_id", &row.id);
    if let Some(existing) = db
        .collection::<Release>(RELEASES)
        .find_one(identity)
        .session(&mut *session)
        .await?
    {
        queue(db, &existing, reason, session, defer_audit).await?;
        if !ids.contains(&existing.id) {
            ids.push(existing.id);
        }
        return Ok(ids);
    }
    let record = row
        .gateway_record_id
        .clone()
        .filter(|v| Uuid::parse_str(v).is_ok());
    let mut release = new_release(state, row, record).await?;
    // A second retained row may name the same remote identity. Use the unique
    // destination indexes, or the reserved record's primary key after drift.
    let mut identity = identity_filter(row);
    identity.insert("gateway_service_id", &release.gateway_service_id);
    if let Some(existing) = db
        .collection::<Release>(RELEASES)
        .find_one(identity)
        .session(&mut *session)
        .await?
    {
        queue(db, &existing, reason, session, defer_audit).await?;
        ids.push(existing.id);
        return Ok(ids);
    }
    if release.record_id.is_some()
        && let Some(existing) = db
            .collection::<Release>(RELEASES)
            .find_one(doc! {"_id":&release.id,"owner_user_id":&row.user_id,"record_id":&release.record_id})
            .session(&mut *session)
            .await?
    {
        queue(db, &existing, reason, session, defer_audit).await?;
        ids.push(existing.id);
        return Ok(ids);
    }
    release.gateway_channel_id = row.gateway_channel_id.clone();
    release.binding_id = row.binding_id.clone().unwrap_or_default();
    release.expected_version = row.gateway_version.filter(|v| *v > 0);
    release.reason = reason;
    release.dispatch_started_at = Some(row.created_at);
    release.provisional_expires_at = None;
    release.due_at = Some(Utc::now());
    release.next_attempt_at = Some(Utc::now());
    let record_recovery = release.gateway_channel_id.is_none()
        && release
            .record_id
            .as_ref()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_some_and(|id| release.binding_id == format!("bnd_{}", id.simple()));
    let proof = !release.binding_id.is_empty()
        && !release.agent_api_key_id.is_empty()
        && (release.expected_version.is_some() || record_recovery);
    release.state = if proof {
        ReleaseState::Due
    } else {
        ReleaseState::ReviewRequired
    };
    if !proof {
        release.last_error = Some("retirement_proof_missing".into());
    }
    db.collection::<Release>(RELEASES)
        .insert_one(&release)
        .session(&mut *session)
        .await?;
    let event = if proof {
        "nyxbot_gateway_release_queued"
    } else {
        "nyxbot_gateway_release_review_required"
    };
    let metadata = json!({"obligation_id":release.id,"channel_id":row.id,"reason":reason});
    release_audit(db, session, &row.user_id, event, metadata, defer_audit).await?;
    if !proof {
        tracing::error!(obligation_id=%release.id, channel_id=%release.channel_id,
            reason="retirement_proof_missing", "Gateway release requires review");
    }
    ids.push(release.id);
    Ok(ids)
}

fn identity_filter(row: &NyxbotChannel) -> Document {
    let mut alternatives = Vec::new();
    if let Some(id) = &row.gateway_channel_id {
        alternatives.push(doc! {"gateway_channel_id":id});
    }
    if let Some(id) = &row.gateway_record_id {
        alternatives.push(doc! {"record_id":id});
    }
    doc! {"owner_user_id":&row.user_id,"$or":alternatives}
}

async fn conversion_owns(
    db: &Database,
    row: &NyxbotChannel,
    session: &mut ClientSession,
) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(crate::models::platform_bot_config::CLEANUP_COLLECTION)
        .find_one(doc! {"kind":"gateway","resource_id":&row.id,"owner_user_id":&row.user_id})
        .session(session)
        .await?
        .is_some())
}

pub(crate) async fn revoke_in_session(
    db: &Database,
    owner: &str,
    key: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    match super::key_service::delete_api_key_in_session(db, owner, key, None, Some(session)).await {
        Ok(_) | Err(AppError::NotFound(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Retire all local authority derived from a NyxBot channel while another
/// installation transaction still owns the parent lock.  Meta reconnects can
/// replace the provider application without having an `AppState` (and without
/// making a remote gateway call), but they must use the same route, follow,
/// notification, and execution fences as ordinary channel retirement.
pub(crate) async fn retire_references_in_session(
    db: &Database,
    row: &NyxbotChannel,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    if row.org_specialist.is_some() {
        super::org_channel_service::lifecycle::retire_in_session(db, session, &row.id, None)
            .await?;
    }
    super::channel_thread_follow_service::suspend_in_session(
        db,
        &row.user_id,
        &row.id,
        reason,
        session,
    )
    .await?;
    db.collection::<Document>(crate::models::assistant_notification::COLLECTION_NAME)
        .delete_many(doc! {"source.channel_id": &row.id})
        .session(&mut *session)
        .await?;
    db.collection::<Document>(crate::models::execution_permission_channel::COLLECTION_NAME)
        .delete_many(doc! {"task.channel_source.channel_id": &row.id})
        .session(&mut *session)
        .await?;

    retire_keys_in_session(db, row, session).await?;
    db.collection::<Document>(CHANNELS)
        .update_one(
            doc! {"_id": &row.id, "user_id": &row.user_id},
            doc! {
                "$inc": {"execution_policy_revision": 1_i64, "notification_epoch": 1_i64},
                "$set": {"status": "disconnected", "owner_sender_ids": [], "last_error": reason,
                    "gateway_no_progress": false, "updated_at": bson::DateTime::now()},
                "$unset": {"gateway_setup_release_id": "", "agent_key_ciphertext": "",
                    crate::services::nyxbot_channel_key::VERSION_PATH: "",
                    "pending_agent_api_key_id": "", "pending_route_api_key_id": "",
                    "link_code_hash": "", "link_code_expires_at": ""},
            },
        )
        .session(&mut *session)
        .await?;
    Ok(())
}

/// Revoke the dedicated route and agent credentials without broadening a
/// grant-scoped content purge to the channel's other retained history.
pub(crate) async fn retire_keys_in_session(
    db: &Database,
    row: &NyxbotChannel,
    session: &mut ClientSession,
) -> AppResult<()> {
    let owner = bot_owner(row).to_owned();
    let mut route_keys = std::collections::BTreeSet::new();
    route_keys.insert(row.route_api_key_id.clone());
    if let Some(key) = row.pending_route_api_key_id.as_deref() {
        route_keys.insert(key.to_owned());
    }
    for key in route_keys.into_iter().filter(|key| !key.is_empty()) {
        super::channel_routing_service::retire_key_routes_in_session(
            db,
            &owner,
            &row.channel_bot_id,
            &key,
            session,
        )
        .await?;
        revoke_in_session(db, &owner, &key, session).await?;
    }
    for key in [
        row.agent_api_key_id.as_deref(),
        row.pending_agent_api_key_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|key| !key.is_empty())
    {
        revoke_in_session(db, &row.user_id, key, session).await?;
    }
    Ok(())
}

/// Retire only a still-unadopted attempt. A failed read/unknown commit never
/// authorizes rollback of a subsequently adopted connection.
pub(crate) async fn retire_attempt(
    state: &AppState,
    id: &str,
    reason: ReleaseReason,
) -> AppResult<()> {
    let state = state.clone();
    let id = id.to_owned();
    let db = state.db.clone();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            let mut filter=doc! {"_id":&id,"$or":[{"state":{"$in":["provisional","due","review_required"]}},
                {"state":"settled"}]};
            if reason==ReleaseReason::StaleSetup {filter.insert("$expr",doc! {"$lte":[{"$ifNull":["$provisional_expires_at",{"$dateAdd":{"startDate":"$updated_at","unit":"minute","amount":SETUP_MINUTES}}]},"$$NOW"]});}
            let Some(release)=db.collection::<Release>(RELEASES).find_one(filter).session(&mut *session).await? else {return Ok(());};
            let row=db.collection::<NyxbotChannel>(CHANNELS).find_one(doc! {"_id":&release.channel_id}).session(&mut *session).await?;
            if let Some(row)=row {
                if row.status=="active" && row.transport=="gateway" && row.agent_api_key_id.as_deref()==Some(&release.agent_api_key_id)
                    && row.gateway_channel_id==release.gateway_channel_id
                    && row.gateway_record_id==release.record_id && row.binding_id.as_deref()==Some(&release.binding_id)
                    && row.route_api_key_id==release.route_api_key_id && row.gateway_setup_release_id.is_none() {
                    db.collection::<Release>(RELEASES).delete_one(doc! {"_id":&id,"state":"provisional"}).session(&mut *session).await?;
                    return Ok(());
                }
                if row.gateway_setup_release_id.as_deref()==Some(&id) {
                    let mut set=doc! {"gateway_no_progress":false,"updated_at":bson::DateTime::now()};
                    let mut unset=doc! {"gateway_setup_release_id":"","pending_agent_api_key_id":"","pending_route_api_key_id":"",
                        "binding_id":"","gateway_source":"","gateway_native_phase":""};
                    if release.state == ReleaseState::Settled
                        && !is_accepted_resolution(release.resolution.as_deref())
                    {
                        // An exact setup marker does not license clearing a
                        // concurrently replaced pending credential or binding.
                        if row.pending_agent_api_key_id.as_deref() != Some(&release.agent_api_key_id) { unset.remove("pending_agent_api_key_id"); }
                        if row.pending_route_api_key_id.as_deref() != Some(&release.route_api_key_id) { unset.remove("pending_route_api_key_id"); }
                        if row.binding_id.as_deref() != Some(&release.binding_id) {
                            unset.remove("binding_id"); unset.remove("gateway_source"); unset.remove("gateway_native_phase");
                        }
                    }
                    if row.status=="pending" {
                        set.insert("status","failed");set.insert("last_error","setup_interrupted");
                        unset.insert("agent_key_ciphertext","");
                        unset.insert(crate::services::nyxbot_channel_key::VERSION_PATH,"");
                        unset.insert("link_code_hash","");unset.insert("link_code_expires_at","");
                    }
                    db.collection::<Document>(CHANNELS).update_one(doc! {"_id":&row.id,"gateway_setup_release_id":&id},doc! {
                        "$inc":{"execution_policy_revision":1_i64},"$set":set,"$unset":unset}).session(&mut *session).await?;
                }
            }
            // Preservation deliberately retains a remote record which may
            // still authenticate callbacks/provider calls with these keys.
            // Read-only observation uses creator_bearer, not these credentials.
            // Detach stale preparation references only; never revoke its keys.
            if release.state == ReleaseState::Settled
                && !is_accepted_resolution(release.resolution.as_deref())
            {
                return Ok(());
            }
            queue(&db,&release,reason,session,false).await?;
            // Fence a due worker's stale local-reference observation as we
            // detach. Only a local-reference review can resume automatically;
            // other uncertainty still requires its existing review process.
            if (release.state == ReleaseState::Due ||
                (release.state == ReleaseState::ReviewRequired && release.last_error.as_deref() == Some("live_reference")))
                && db.collection::<Document>(CHANNELS).find_one(live_filter(&release)).session(&mut *session).await?.is_none() {
                db.collection::<Document>(RELEASES).update_one(doc! {"_id":&id,"revision":release.revision},
                    doc! {"$set":{"state":"due","claim_id":bson::Bson::Null,"lease_until":bson::Bson::Null,
                        "next_attempt_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()},"$inc":{"revision":1_i64}}).session(&mut *session).await?;
            }
            revoke_in_session(&db,&release.owner_user_id,&release.agent_api_key_id,session).await?;
            revoke_in_session(&db,&release.bot_owner_id,&release.route_api_key_id,session).await?;
            super::channel_routing_service::retire_key_routes_in_session(&db,&release.bot_owner_id,&release.channel_bot_id,&release.route_api_key_id,session).await?;
            Ok(())
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)
}

pub(crate) async fn retire_connection(
    state: &AppState,
    row: &NyxbotChannel,
    reason: ReleaseReason,
    status: &str,
    error: Option<&str>,
) -> AppResult<Vec<String>> {
    retire_connection_checked(state, row, reason, status, error, None, None).await
}

pub(crate) async fn disconnect_as(
    state: &AppState,
    row: &NyxbotChannel,
    actor: &str,
) -> AppResult<Vec<String>> {
    retire_connection_checked(
        state,
        row,
        ReleaseReason::Disconnect,
        "disconnected",
        None,
        Some(actor),
        None,
    )
    .await
}

struct RepairGuard {
    actor: String,
    meta_callback: Option<String>,
}

pub(crate) async fn retire_for_repair(
    state: &AppState,
    actor: &str,
    expected: &NyxbotChannel,
    meta_callback: Option<&str>,
) -> AppResult<Vec<String>> {
    retire_connection_checked(
        state,
        expected,
        ReleaseReason::Disconnect,
        "disconnected",
        None,
        Some(actor),
        Some(RepairGuard {
            actor: actor.into(),
            meta_callback: meta_callback.map(str::to_owned),
        }),
    )
    .await
}

async fn retire_connection_checked(
    state: &AppState,
    row: &NyxbotChannel,
    reason: ReleaseReason,
    status: &str,
    error: Option<&str>,
    manager: Option<&str>,
    repair: Option<RepairGuard>,
) -> AppResult<Vec<String>> {
    let manager = manager.map(str::to_owned);
    let scoped_state = state.clone();
    let db = state.db.clone();
    let scoped_row = row.clone();
    let status = status.to_owned();
    let error = error.map(str::to_owned);
    let mut session = db.client().start_session().await?;
    let (ids, retired_org_thread) = session.start_transaction().and_run2(async move |session| {
        let state = &scoped_state;
        let row = &scoped_row;
        let work:AppResult<_>=Box::pin(async {
            let current=db.collection::<NyxbotChannel>(CHANNELS).find_one(doc! {"_id":&row.id,"user_id":&row.user_id}).session(&mut *session).await?.ok_or_else(conflict)?;
            if let Some(repair) = &repair {
                super::channel_bot_service::fence_owner_management(
                    &db, session, &repair.actor, bot_owner(&current),
                ).await?;
                super::platform_bot_authority::fence_personal_routes(
                    &db, &current.channel_bot_id, bot_owner(&current), session,
                ).await?;
                // The write below contends with activation/relinking. Revalidate
                // the exact repair snapshot on every transaction retry before
                // retiring any route, key, follow or gateway release.
                if !repair_snapshot_matches(row, &current) {
                    return Err(AppError::Conflict("Channel assignment changed during repair".into()));
                }
                if let Some(callback) = &repair.meta_callback {
                    super::nyxbot_channel_query_service::require_no_competing_meta_default(
                        &db, session, &current,
                    ).await?;
                    if super::nyxbot_channel_query_service::meta_default_matches(
                        &db, &current, callback, Some(&mut *session),
                    ).await? {
                        return Err(AppError::Conflict("This inbox route recovered during repair. Check its current assignment".into()));
                    }
                }
            }
            if (reason==ReleaseReason::SetupFailed && current.status!="pending") || (reason==ReleaseReason::OrgAccessLost && !matches!(current.status.as_str(),"pending"|"active")) {return Ok((Vec::new(), false));}
            if let Some(actor) = manager.as_deref() && let Some(binding) = current.org_specialist.as_ref() {
                let target = db.collection::<crate::models::assistant_agent::AssistantAgent>(crate::models::assistant_agent::COLLECTION_NAME)
                    .find_one(doc! {"_id":&current.agent_id,"user_id":&binding.org_id}).session(&mut *session).await?.ok_or_else(conflict)?;
                super::org_agent_service::fence_maintenance(&db,session,actor,&target).await?;
                super::org_channel_service::live_doc(&db,session,"org_memberships",doc! {"org_user_id":&binding.org_id,"member_user_id":actor,"revoked_at":null,"role":"admin"},true).await?;
            }
            let ids=retire_in_session(state,&current,reason,session).await?;
            if current.org_specialist.is_some() {super::org_channel_service::lifecycle::retire_in_session(&db,session,&current.id,None).await?;}
            db.collection::<Document>(CHANNELS).update_one(doc! {"_id":&current.id},doc! {"$inc":{"execution_policy_revision":1_i64,"notification_epoch":1_i64},"$set":{"status":&status,"last_error":&error,"gateway_no_progress":false,"updated_at":bson::DateTime::now()},
                "$unset":{"gateway_setup_release_id":"","agent_key_ciphertext":"",crate::services::nyxbot_channel_key::VERSION_PATH:"","pending_agent_api_key_id":"","pending_route_api_key_id":"","link_code_hash":"","link_code_expires_at":""}}).session(&mut *session).await?;
            super::channel_thread_follow_service::suspend_in_session(&db,&current.user_id,&current.id,error.as_deref().unwrap_or("disconnected"),session).await?;
            db.collection::<Document>(crate::models::assistant_notification::COLLECTION_NAME)
                .delete_many(doc! {"source.channel_id":&current.id}).session(&mut *session).await?;
            db.collection::<Document>(crate::models::execution_permission_channel::COLLECTION_NAME).delete_many(
                doc!{"task.channel_source.channel_id":&current.id}).session(&mut *session).await?;
            retire_keys_in_session(&db, &current, session).await?;
            if reason == ReleaseReason::OrgAccessLost {
                audit(&db, session, &current.user_id, "nyxbot_channel_org_access_lost",
                    json!({"channel_agent_id":current.id,"platform":current.platform})).await?;
            }
            Ok((ids, current.transport == "gateway" && current.org_specialist.is_some() && matches!(current.platform.as_str(), "lark" | "feishu")))
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)?;
    if retired_org_thread {
        super::org_thread_notice::after_retirement(state.db.clone(), row.id.clone());
    }
    Ok(ids)
}

fn repair_snapshot_matches(expected: &NyxbotChannel, current: &NyxbotChannel) -> bool {
    expected.channel_bot_id == current.channel_bot_id
        && expected.bot_owner_id == current.bot_owner_id
        && expected.execution_policy_revision == current.execution_policy_revision
        && expected.notification_epoch == current.notification_epoch
        && expected.status == current.status
        && expected.delivery_status == current.delivery_status
        && expected.agent_id == current.agent_id
        && expected.route_id == current.route_id
        && expected.route_api_key_id == current.route_api_key_id
        && expected.agent_api_key_id == current.agent_api_key_id
        && expected.pending_route_api_key_id == current.pending_route_api_key_id
        && expected.pending_agent_api_key_id == current.pending_agent_api_key_id
        && expected.gateway_setup_release_id == current.gateway_setup_release_id
        && expected.gateway_version == current.gateway_version
        && expected.binding_id == current.binding_id
        && expected.updated_at == current.updated_at
}

fn live_filter(release: &Release) -> Document {
    let mut identity = vec![
        doc! {"agent_api_key_id":&release.agent_api_key_id},
        doc! {"pending_agent_api_key_id":&release.agent_api_key_id},
        doc! {"route_api_key_id":&release.route_api_key_id},
        doc! {"pending_route_api_key_id":&release.route_api_key_id},
        doc! {"binding_id":&release.binding_id},
    ];
    if let Some(id) = &release.gateway_channel_id {
        identity.push(doc! {"gateway_channel_id":id});
    }
    if let Some(id) = &release.record_id {
        identity.push(doc! {"gateway_record_id":id});
    }
    // The retired pending attempt's own working direct route is unrelated.
    doc! {"status":{"$in":["pending","active"]},"$or":identity}
}

async fn live_reference(db: &Database, release: &Release) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(CHANNELS)
        .find_one(live_filter(release))
        .await?
        .is_some())
}

fn claim_fence(release: &Release) -> Document {
    doc! {"_id":&release.id,"claim_id":&release.claim_id,"revision":release.revision,"state":"due","$expr":{"$gt":["$lease_until","$$NOW"]}}
}

async fn release_attempts(db: &Database, remaining: usize) -> usize {
    if remaining == 0 {
        return 0;
    }
    match db
        .collection::<Document>(RELEASES)
        .find_one(due_release())
        .projection(doc! {"_id":1})
        .await
    {
        Ok(None) => 0,
        Ok(Some(_)) => remaining,
        Err(_) => {
            tracing::warn!("Release selection failed, checking individual claims");
            remaining
        }
    }
}

fn due_release() -> Document {
    doc! {"state":"due","$expr":{"$and":[{"$lte":["$next_attempt_at","$$NOW"]},
    {"$lte":[{"$ifNull":["$lease_until",bson::DateTime::from_millis(0)]},"$$NOW"]}]}}
}

pub(crate) async fn claim(db: &Database, id: Option<&str>) -> AppResult<Option<Release>> {
    let mut filter = due_release();
    if let Some(id) = id {
        filter.insert("_id", id);
    }
    Ok(db.collection::<Release>(RELEASES).find_one_and_update(filter,vec![doc! {"$set":{"claim_id":Uuid::new_v4().to_string(),
        "lease_until":{"$dateAdd":{"startDate":"$$NOW","unit":"second","amount":120_i64}},"updated_at":"$$NOW",
        "revision":{"$add":["$revision",1_i64]},"attempt_count":{"$add":["$attempt_count",1_i64]}}}])
        .sort(doc! {"next_attempt_at":1,"_id":1}).return_document(ReturnDocument::After).await?)
}

async fn admit(db: &Database, release: &Release) -> AppResult<()> {
    if db
        .collection::<Document>(RELEASES)
        .find_one(claim_fence(release))
        .await?
        .is_none()
    {
        return Err(conflict());
    }
    if live_reference(db, release).await? {
        return Err(conflict());
    }
    Ok(())
}

async fn transition(
    db: &Database,
    release: &Release,
    state: ReleaseState,
    code: &str,
    observed: Option<i64>,
    answer: Answer,
) -> AppResult<bool> {
    let db = db.clone();
    let release = release.clone();
    let code = code.to_owned();
    let mut session = db.client().start_session().await?;
    let log_id = release.id.clone();
    let log_channel = release.channel_id.clone();
    let log_code = code.clone();
    let changed=session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            let now=Utc::now();
            let mut set=doc! {"state":bson::to_bson(&state).map_err(|_| conflict())?,"last_error":&code,"last_gateway_answer":bson::to_bson(&answer).map_err(|_|conflict())?,"observed_version":observed,
                "claim_id":bson::Bson::Null,"lease_until":bson::Bson::Null,"updated_at":bson::DateTime::from_chrono(now)};
            if state == ReleaseState::ReviewRequired && release.review_reason.is_none() {
                set.insert("review_reason", diagnostic_reason(Some(&code)));
            }
            if state!=ReleaseState::Settled {set.insert("next_attempt_at",bson::DateTime::from_chrono(now+Duration::seconds(backoff(release.attempt_count))));}
            if state==ReleaseState::Settled {set.insert("settled_at",bson::DateTime::from_chrono(now));set.insert("resolution",&code);}
            if db.collection::<Document>(RELEASES).update_one(claim_fence(&release),doc! {"$set":set,"$inc":{"revision":1_i64}}).session(&mut *session).await?.matched_count!=1 {return Ok(false);}
            if state!=ReleaseState::Due && (state != release.state || release.last_error.as_deref() != Some(code.as_str())) {
                audit(&db,session,&release.owner_user_id,if state==ReleaseState::Settled {"nyxbot_gateway_release_settled"} else {"nyxbot_gateway_release_review_required"},
                    json!({"obligation_id":release.id,"channel_id":release.channel_id,"reason":code})).await?;
            }
            if state != ReleaseState::Settled {
                recovery::failed_audit(&db, session, &release, state, &code, answer,
                    now + Duration::seconds(backoff(release.attempt_count))).await?;
            }
            Ok(true)
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)?;
    if changed && state == ReleaseState::ReviewRequired {
        tracing::error!(obligation_id=%log_id,channel_id=%log_channel,reason=log_code,"Gateway release requires review");
    }
    Ok(changed)
}

fn backoff(attempt: i64) -> i64 {
    if attempt >= 8 {
        3600
    } else {
        30_i64 << (attempt.max(1) - 1)
    }
}

pub(crate) async fn destination(state: &AppState, release: &Release) -> AppResult<bool> {
    let row =
        match super::assistant_service::resolve_admin_service_by_slug(&state.db, "cmaeg").await {
            Ok(row) => row,
            Err(AppError::Internal(_)) => return Ok(false),
            Err(_) => return Err(AppError::OAuthAuthorityUnavailable),
        };
    Ok(row.id == release.gateway_service_id
        && row.base_url.trim_end_matches('/') == release.gateway_base_url
        && state.config.accepts_jwt_issuer(&release.creator_issuer))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindingRepairOutcome {
    Repaired,
    Refused(&'static str),
    Deferred(&'static str),
}

/// Return the only binding that can belong to a gateway record created by
/// NyxID. This is deliberately strict: malformed or non-canonical record IDs
/// are never repaired from a caller-provided binding.
fn derived_binding(row: &NyxbotChannel) -> Option<String> {
    let record = row.gateway_record_id.as_deref()?;
    let uuid = Uuid::parse_str(record).ok()?;
    (uuid.to_string() == record).then(|| format!("bnd_{}", uuid.simple()))
}

fn repair_candidate(row: &NyxbotChannel) -> Option<String> {
    if row.status != "active"
        || row.transport != "gateway"
        || row.gateway_source.is_some()
        || row.bot_owner_id.is_some()
        || row.org_specialist.is_some()
        || row.gateway_setup_release_id.is_some()
        || row.pending_agent_api_key_id.is_some()
        || row.pending_route_api_key_id.is_some()
        || row.gateway_channel_id.as_deref().is_none_or(str::is_empty)
        || row.gateway_version.is_none_or(|version| version <= 0)
        || row.route_id.as_deref().is_none_or(str::is_empty)
        || row.agent_api_key_id.as_deref().is_none_or(str::is_empty)
    {
        return None;
    }
    let expected = derived_binding(row)?;
    (row.binding_id.as_deref() != Some(expected.as_str())).then_some(expected)
}

async fn audit_binding_repair_event(
    state: AppState,
    row: NyxbotChannel,
    event: String,
    trigger: &'static str,
    reason: &'static str,
) {
    let actor = super::audit_service::AuditActor {
        user_id: row.user_id.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let _ = super::audit_service::log_actor_event(
        state.db.clone(),
        &actor,
        event,
        Some(json!({
            "channel_agent_id": row.id,
            "trigger": trigger,
            "mode": "in_place",
            "reason": reason,
        })),
    )
    .await;
}

fn binding_repair_due(now: chrono::DateTime<Utc>) -> Document {
    doc! {"$and": [
        {"$or": [
            {"gateway_binding_repair_checked_at": bson::Bson::Null},
            {"gateway_binding_repair_checked_at": {"$lte": bson::DateTime::from_chrono(now - Duration::minutes(BINDING_REPAIR_WINDOW_MINUTES))}},
        ]},
        {"$or": [
            {"gateway_binding_repair_retry_at": bson::Bson::Null},
            {"gateway_binding_repair_retry_at": {"$lte": bson::DateTime::from_chrono(now)}},
        ]},
    ]}
}

async fn claim_binding_repair(
    state: AppState,
    row: NyxbotChannel,
    trigger: &'static str,
) -> AppResult<Option<(NyxbotChannel, String, bson::DateTime)>> {
    let Some(expected) = repair_candidate(&row) else {
        return Ok(None);
    };
    let now = bson::DateTime::now();
    let mut filter = doc! {
        "_id": &row.id,
        "user_id": &row.user_id,
        "status": "active",
        "transport": "gateway",
        "gateway_source": bson::Bson::Null,
        "bot_owner_id": bson::Bson::Null,
        "org_specialist": bson::Bson::Null,
        "gateway_record_id": row.gateway_record_id.as_deref(),
        "gateway_channel_id": row.gateway_channel_id.as_deref(),
        "gateway_version": row.gateway_version,
        "agent_api_key_id": &row.agent_api_key_id,
        "route_api_key_id": &row.route_api_key_id,
        "route_id": &row.route_id,
        "channel_bot_id": &row.channel_bot_id,
        "$expr":{"$eq":[{"$ifNull":["$execution_policy_revision",0_i64]},row.execution_policy_revision]},
        "gateway_setup_release_id": bson::Bson::Null,
        "pending_agent_api_key_id": bson::Bson::Null,
        "pending_route_api_key_id": bson::Bson::Null,
        "binding_id": {"$ne": &expected},
    };
    filter.extend(binding_repair_due(now.to_chrono()));
    let update = doc! {
        "$set": {
            "gateway_binding_repair_checked_at": now,
        },
    };
    let db = state.db.clone();
    let mut session = db.client().start_session().await?;
    let claimed = session
        .start_transaction()
        .and_run(
            (db, filter, update, expected, now, trigger.to_owned()),
            |session, context| {
                let (db, filter, update, expected, now, trigger) = context.clone();
                Box::pin(async move {
                    let work: AppResult<_> = async {
                        let updated = db
                            .collection::<NyxbotChannel>(CHANNELS)
                            .find_one_and_update(filter.clone(), update.clone())
                            .session(&mut *session)
                            .await?;
                        let Some(claimed) = updated else {
                            return Ok(None);
                        };
                        audit(
                            &db,
                            session,
                            &claimed.user_id,
                            "nyxbot_gateway_binding_repair_scheduled",
                            json!({
                                "channel_agent_id": claimed.id,
                                "trigger": trigger,
                                "mode": "in_place",
                            }),
                        )
                        .await?;
                        Ok(Some((claimed, expected.clone(), now)))
                    }
                    .await;
                    transactions::transaction_result(work)
                })
            },
        )
        .await
        .map_err(transactions::map_transaction_error)?;
    Ok(claimed)
}

async fn binding_repair_refused(
    state: AppState,
    row: NyxbotChannel,
    checked: bson::DateTime,
    trigger: &'static str,
    reason: &'static str,
) -> AppResult<BindingRepairOutcome> {
    // Persist before reporting Refused. The claim fence prevents an old
    // proof from extending a newer attempt's cooldown.
    state.db.collection::<Document>(CHANNELS).update_one(
        doc! {"_id": &row.id, "user_id": &row.user_id, "gateway_binding_repair_checked_at": checked},
        doc! {"$set": {"gateway_binding_repair_retry_at": bson::DateTime::from_chrono(Utc::now() + Duration::hours(BINDING_REPAIR_REFUSED_HOURS))}},
    ).await?;
    audit_binding_repair_event(
        state,
        row,
        "nyxbot_gateway_binding_repair_refused".to_owned(),
        trigger,
        reason,
    )
    .await;
    Ok(BindingRepairOutcome::Refused(reason))
}

async fn binding_repair_deferred(
    state: AppState,
    row: NyxbotChannel,
    trigger: &'static str,
    reason: &'static str,
) -> AppResult<BindingRepairOutcome> {
    audit_binding_repair_event(
        state,
        row,
        "nyxbot_gateway_binding_repair_deferred".to_owned(),
        trigger,
        reason,
    )
    .await;
    Ok(BindingRepairOutcome::Deferred(reason))
}

async fn binding_repair_key(db: &Database, owner: &str, id: &str) -> AppResult<Option<ApiKey>> {
    let key = db
        .collection::<ApiKey>(KEYS)
        .find_one(doc! {"_id":id,"user_id":owner,"is_active":true})
        .await?;
    if let Some(key) = key
        && crate::services::key_service::client_keys::allowed(db, &key, None).await?
    {
        return Ok(Some(key));
    }
    Ok(None)
}

async fn prove_and_repair_binding(
    state: AppState,
    row: NyxbotChannel,
    expected: String,
    checked: bson::DateTime,
    trigger: &'static str,
) -> AppResult<BindingRepairOutcome> {
    if row.gateway_source.is_some() || row.bot_owner_id.is_some() {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "authority_scope",
        )
        .await;
    }
    match super::platform_bot_authority::require_personal_routes(&state.db, &row.channel_bot_id)
        .await
    {
        Ok(()) => {}
        Err(AppError::Forbidden(_)) => {
            return binding_repair_refused(
                state.clone(),
                row.clone(),
                checked,
                trigger,
                "native_entry",
            )
            .await;
        }
        Err(_) => {
            return binding_repair_deferred(
                state.clone(),
                row.clone(),
                trigger,
                "authority_unavailable",
            )
            .await;
        }
    }
    if state
        .db
        .collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc! {"_id":&row.channel_bot_id,"user_id":&row.user_id,"is_active":true})
        .await?
        .is_none()
    {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "bot_authority_changed",
        )
        .await;
    }
    let Some(agent_key_id) = row.agent_api_key_id.as_deref() else {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "provider_key_missing",
        )
        .await;
    };
    let owner = row.user_id.as_str();
    let Some(agent_key) = binding_repair_key(&state.db, owner, agent_key_id).await? else {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "provider_key_revoked",
        )
        .await;
    };
    if agent_key
        .expires_at
        .is_some_and(|expires| expires <= Utc::now())
    {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "provider_key_expired",
        )
        .await;
    }
    let Some(route_key) = binding_repair_key(&state.db, owner, &row.route_api_key_id).await? else {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "route_key_revoked",
        )
        .await;
    };
    if route_key
        .expires_at
        .is_some_and(|expires| expires <= Utc::now())
    {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "route_key_expired",
        )
        .await;
    }
    let Some(route_id) = row.route_id.as_deref() else {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "route_missing",
        )
        .await;
    };
    if state
        .db
        .collection::<crate::models::channel_conversation::ChannelConversation>(
            crate::models::channel_conversation::COLLECTION_NAME,
        )
        .find_one(doc! {
            "_id": route_id,
            "user_id": owner,
            "agent_api_key_id": &row.route_api_key_id,
            "is_active": true,
        })
        .await?
        .is_none()
    {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "route_changed",
        )
        .await;
    }
    if state
        .db
        .collection::<Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id":owner,"is_active":true})
        .await?
        .is_none()
    {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "owner_revoked",
        )
        .await;
    }
    let mut release = new_release(&state, &row, row.gateway_record_id.clone()).await?;
    release.gateway_channel_id = row.gateway_channel_id.clone();
    release.binding_id = expected.to_owned();
    release.agent_api_key_id = agent_key.id.clone();
    release.route_api_key_id = route_key.id.clone();
    release.expected_version = row.gateway_version;
    if !destination(&state, &release).await? {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "gateway_destination_changed",
        )
        .await;
    }
    let Some(record) = release.record_id.as_deref() else {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "record_missing",
        )
        .await;
    };
    let bearer =
        crate::services::nyxbot_gateway_service::creator_bearer(&state, &release.owner_user_id)?;
    let path = format!("/channel-records/{}", encoded(record));
    // Erase the borrowed HTTP helper's future here, before composing it into
    // the owned task; this keeps Send checking local to these concrete borrows.
    let request: futures::future::BoxFuture<'_, AppResult<gateway::GatewayResponse>> =
        Box::pin(gateway::gateway_call_at_base(
            &release.gateway_base_url,
            reqwest::Method::GET,
            &path,
            &bearer,
            None,
            None,
        ));
    let response = match request.await {
        Ok(response) => response,
        Err(_) => {
            return binding_repair_deferred(
                state.clone(),
                row.clone(),
                trigger,
                "gateway_unavailable",
            )
            .await;
        }
    };
    let matching = match response.status {
        200 => matches!(
            remote_identity(&release, &response.body),
            Observation::Matching { .. }
        ),
        401 | 403 => {
            return binding_repair_refused(
                state.clone(),
                row.clone(),
                checked,
                trigger,
                "gateway_authority_refused",
            )
            .await;
        }
        404 => {
            return binding_repair_refused(
                state.clone(),
                row.clone(),
                checked,
                trigger,
                "remote_record_missing",
            )
            .await;
        }
        400..=499 => false,
        _ => {
            return binding_repair_deferred(
                state.clone(),
                row.clone(),
                trigger,
                "gateway_unavailable",
            )
            .await;
        }
    };
    if !matching {
        return binding_repair_refused(
            state.clone(),
            row.clone(),
            checked,
            trigger,
            "remote_identity_mismatch",
        )
        .await;
    }
    let applied =
        apply_binding_repair(state.clone(), row.clone(), expected, checked, trigger).await;
    match applied {
        Ok(()) => {}
        Err(AppError::Conflict(_) | AppError::Forbidden(_)) => {
            return binding_repair_refused(
                state.clone(),
                row.clone(),
                checked,
                trigger,
                "concurrent_change",
            )
            .await;
        }
        Err(error) => return Err(error),
    }
    Ok(BindingRepairOutcome::Repaired)
}

/// Owned and explicitly Send: both detached provider work and maintenance use
/// this boundary without carrying caller borrows through Mongo transactions.
pub(crate) fn repair_binding_on_refusal(
    state: AppState,
    row: NyxbotChannel,
    trigger: &'static str,
) -> futures::future::BoxFuture<'static, AppResult<BindingRepairOutcome>> {
    Box::pin(async move {
        let Some((claimed, expected, checked)) =
            claim_binding_repair(state.clone(), row, trigger).await?
        else {
            return Ok(BindingRepairOutcome::Deferred("not_due"));
        };
        match prove_and_repair_binding(state.clone(), claimed.clone(), expected, checked, trigger)
            .await
        {
            Ok(outcome) => Ok(outcome),
            Err(_) => binding_repair_deferred(state, claimed, trigger, "repair_unavailable").await,
        }
    })
}

async fn apply_binding_repair(
    state: AppState,
    row: NyxbotChannel,
    expected: String,
    checked: bson::DateTime,
    trigger: &'static str,
) -> AppResult<()> {
    let old_binding = row
        .binding_id
        .as_deref()
        .map(|value| bson::Bson::String(value.to_owned()))
        .unwrap_or(bson::Bson::Null);
    // Recheck and write-fence local authority after the remote read. Revoking
    // a key, converting the bot or replacing the link must win over stale proof.
    let db = state.db.clone();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run((db, row, expected, old_binding, checked, trigger.to_owned()), |session, context| {
        let (db, row, expected, old_binding, checked, trigger) = context.clone();
        Box::pin(async move {
        let work: AppResult<()> = async {
            super::platform_bot_authority::fence_personal_routes(&db, &row.channel_bot_id, &row.user_id, session).await?;
            if db.collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
                .find_one(doc! {"_id":&row.channel_bot_id,"user_id":&row.user_id,"is_active":true})
                .session(&mut *session).await?.is_none() { return Err(conflict()); }
            for key in [row.agent_api_key_id.clone().unwrap_or_default(), row.route_api_key_id.clone()] {
                let live = crate::services::key_service::client_keys::fence_current(&db,session,
                    doc! {"_id":key,"user_id":&row.user_id,"is_active":true,
                        "$or":[{"expires_at":bson::Bson::Null},{"expires_at":{"$gt":bson::DateTime::now()}}]},
                    doc! {"$inc":{"route_binding_revision":1_i64}},
                ).await?;
                if !live { return Err(conflict()); }
            }
            let owner = db.collection::<Document>(crate::models::user::COLLECTION_NAME).update_one(
                doc! {"_id":&row.user_id,"is_active":true},
                doc! {"$inc":{"gateway_binding_repair_revision":1_i64}},
            ).session(&mut *session).await?;
            if owner.matched_count != 1 { return Err(conflict()); }
            let route = db.collection::<Document>(crate::models::channel_conversation::COLLECTION_NAME).update_one(
                doc! {"_id":&row.route_id,"user_id":&row.user_id,"channel_bot_id":&row.channel_bot_id,
                    "agent_api_key_id":&row.route_api_key_id,"is_active":true},
                doc! {"$set":{"updated_at":bson::DateTime::now()}},
            ).session(&mut *session).await?;
            if route.matched_count != 1 { return Err(conflict()); }
            let updated = db.collection::<Document>(CHANNELS).update_one(
                doc! {
                    "_id": &row.id, "user_id": &row.user_id, "channel_bot_id": &row.channel_bot_id,
                    "status": "active", "transport": "gateway",
                    "gateway_source":bson::Bson::Null, "bot_owner_id":bson::Bson::Null,
                    "org_specialist":bson::Bson::Null, "gateway_setup_release_id":bson::Bson::Null,
                    "pending_agent_api_key_id":bson::Bson::Null,"pending_route_api_key_id":bson::Bson::Null,
                    "gateway_record_id": &row.gateway_record_id,"gateway_channel_id": &row.gateway_channel_id,
                    "gateway_version": row.gateway_version,"route_id": &row.route_id,
                    "route_api_key_id": &row.route_api_key_id,"agent_api_key_id": &row.agent_api_key_id,
                    "gateway_binding_repair_checked_at": checked,
                    "$expr":{"$eq":[{"$ifNull":["$execution_policy_revision",0_i64]},row.execution_policy_revision]},
                    "binding_id": &old_binding,
                },
                doc! {"$set":{"binding_id":&expected,"updated_at":bson::DateTime::now()}},
            ).session(&mut *session).await?;
            if updated.matched_count != 1 { return Err(conflict()); }
            audit(&db, session, &row.user_id, "nyxbot_gateway_binding_repaired",
                json!({"channel_agent_id":row.id,"trigger":trigger,"mode":"in_place","reason":"remote_identity_verified"})).await?;
            Ok(())
        }.await;
        transactions::transaction_result(work)
        })
    }).await.map_err(transactions::map_transaction_error)
}

/// Bounded legacy repair. Only rows with a deterministic identity are sent to
/// the authenticated remote proof; all other rows remain refused.
pub(crate) async fn repair_stale_bindings_sweep(state: &AppState) -> AppResult<()> {
    let now = Utc::now();
    let mut filter = doc! {
        "status": "active",
        "transport": "gateway",
        "gateway_source": bson::Bson::Null,
        "bot_owner_id": bson::Bson::Null,
        "org_specialist": bson::Bson::Null,
        "gateway_record_id": {"$regex":"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"},
        "gateway_channel_id": {"$type":"string","$ne":""},
        "gateway_version": {"$gt":0_i64},
        "gateway_setup_release_id": bson::Bson::Null,
        "pending_agent_api_key_id": bson::Bson::Null,
        "pending_route_api_key_id": bson::Bson::Null,
        "route_id":{"$type":"string","$ne":""},
        "agent_api_key_id":{"$type":"string","$ne":""},
        "$expr":{"$ne":[{"$ifNull":["$binding_id",""]},{"$concat":["bnd_",{"$replaceAll":{
            "input":{"$convert":{"input":"$gateway_record_id","to":"string","onError":"","onNull":""}},"find":"-","replacement":""}}]}]},
    };
    filter.extend(binding_repair_due(now));
    let rows: Vec<Document> = state
        .db
        .collection(CHANNELS)
        .find(filter)
        .sort(doc! {"gateway_binding_repair_checked_at":1,"_id":1})
        .limit(BINDING_REPAIR_BATCH)
        .await?
        .try_collect()
        .await?;
    let mut malformed = false;
    for document in rows {
        let Some(_claim) = state.shutdown.background() else {
            break;
        };
        let row = match bson::from_document::<NyxbotChannel>(document.clone()) {
            Ok(row) => row,
            Err(_) => {
                malformed = true;
                // Rotate malformed rows out of the bounded batch. Match the
                // observed timestamps so concurrent claims/repairs still win.
                state.db.collection::<Document>(CHANNELS).update_one(
                    doc! {
                        "_id": document.get("_id").cloned().unwrap_or(bson::Bson::Null),
                        "gateway_binding_repair_checked_at": document.get("gateway_binding_repair_checked_at").cloned().unwrap_or(bson::Bson::Null),
                        "gateway_binding_repair_retry_at": document.get("gateway_binding_repair_retry_at").cloned().unwrap_or(bson::Bson::Null),
                    },
                    doc! {"$set": {
                        "gateway_binding_repair_checked_at": bson::DateTime::from_chrono(now),
                        "gateway_binding_repair_retry_at": bson::DateTime::from_chrono(now + Duration::hours(BINDING_REPAIR_REFUSED_HOURS)),
                    }},
                ).await?;
                continue;
            }
        };
        let _ = repair_binding_on_refusal(state.clone(), row, "sweep").await;
    }
    if malformed {
        tracing::warn!(
            code = "gateway_binding_repair_row_invalid",
            "Gateway binding repair skipped malformed rows"
        );
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Observation {
    Missing,
    Matching { channel_id: String, version: i64 },
    Changed { version: Option<i64> },
    Malformed,
    DestinationChanged,
    LiveReference,
    OwnerUnavailable,
}

impl Observation {
    fn status(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Matching { .. } => "matching",
            Self::Changed { .. } => "changed",
            Self::Malformed => "malformed",
            Self::DestinationChanged => "destination_changed",
            Self::LiveReference => "live_reference",
            Self::OwnerUnavailable => "owner_unavailable",
        }
    }
}

fn remote_identity(release: &Release, body: &Value) -> Observation {
    // Only record-id recovery of an unknown channel may capture a first version.
    // A known legacy channel without acknowledged version proof stays in review.
    if release.gateway_channel_id.is_some() && release.expected_version.is_none_or(|v| v <= 0) {
        return Observation::Malformed;
    }
    let version = body["version"].as_i64().filter(|v| *v > 0);
    let channel = body["channel_id"].as_str().filter(|v| valid_channel_id(v));
    if release.gateway_channel_id.is_none()
        && release
            .record_id
            .as_ref()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_none_or(|id| release.binding_id != format!("bnd_{}", id.simple()))
    {
        return Observation::Malformed;
    }
    let definition = &body["definition"];
    let sources = definition["sources"].as_array();
    let source_matches = if let Some(native) = &release.gateway_source {
        sources.is_some_and(|sources| {
            sources.len() == 1
                && super::nyxbot_gateway_source::matches_identity(native, &sources[0])
        })
    } else {
        sources.is_some_and(|sources| {
            sources.iter().any(|source| {
                source["type"] == "nyxid_relay"
                    && source["issuer"] == release.creator_issuer
                    && source["key_id"] == release.route_api_key_id
                    && source["platform"] == release.platform
            })
        })
    };
    let owner = &definition["owner"]["subject"];
    if release
        .record_id
        .as_deref()
        .is_some_and(|id| body["record_id"].as_str() != Some(id))
        || body["provider"]["slug"] != "nyxbot"
        || body["provider"]["binding_id"] != release.binding_id
        || definition["owner"]["kind"] != "human"
        || owner != &json!(release.owner_user_id)
        || !source_matches
    {
        return Observation::Malformed;
    }
    let (Some(channel), Some(version)) = (channel, version) else {
        return Observation::Malformed;
    };
    if release
        .gateway_channel_id
        .as_deref()
        .is_some_and(|id| id != channel)
        || release.expected_version.is_some_and(|v| v != version)
    {
        return Observation::Changed {
            version: Some(version),
        };
    }
    Observation::Matching {
        channel_id: channel.into(),
        version,
    }
}

pub(crate) async fn observe(state: &AppState, release: &Release) -> AppResult<Observation> {
    observe_with_answer(state, release).await.0
}

async fn observe_with_answer(
    state: &AppState,
    release: &Release,
) -> (AppResult<Observation>, Answer) {
    let mut answer = Answer::NotRequested;
    let result = observe_inner(state, release, &mut answer).await;
    (result, answer)
}

async fn observe_inner(
    state: &AppState,
    release: &Release,
    answer: &mut Answer,
) -> AppResult<Observation> {
    if !destination(state, release).await? {
        return Ok(Observation::DestinationChanged);
    }
    if live_reference(&state.db, release).await? {
        return Ok(Observation::LiveReference);
    }
    if state
        .db
        .collection::<Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id":&release.owner_user_id,"is_active":true})
        .await
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?
        .is_none()
    {
        return Ok(Observation::OwnerUnavailable);
    }
    let bearer = gateway::creator_bearer(state, &release.owner_user_id)?;
    let path = if let Some(record) = &release.record_id {
        format!("/channel-records/{}", encoded(record))
    } else if let Some(channel) = &release.gateway_channel_id {
        format!("/channels/{}", encoded(channel))
    } else {
        return Ok(Observation::Malformed);
    };
    let response = gateway::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::GET,
        &path,
        &bearer,
        None,
        None,
    )
    .await;
    *answer = Answer::from_response(&response);
    let response = match response {
        Err(AppError::ValidationError(code)) if code == "gateway_invalid_response" => {
            return Ok(Observation::Malformed);
        }
        result => result?,
    };
    match response.status {
        404 => {
            // This is only a candidate for durable absence proof. CMA's record
            // lookup can hide a retained record after origin/sealing changes.
            // The worker must negotiate and validate a cancellation receipt;
            // read-only inspection never issues the cancellation POST.
            if release.create_provider_refused
                && release.platform == "telegram"
                && release.gateway_channel_id.is_none()
                && state.config.accepts_jwt_issuer(&release.creator_issuer)
                && release.record_id.as_deref().is_some_and(|record| {
                    Uuid::parse_str(record).is_ok_and(|id| {
                        id.to_string() == record
                            && release.binding_id == format!("bnd_{}", id.simple())
                    })
                })
                && response.body["status"] == 404
                && response.body["code"] == "channel_not_found"
            {
                *answer = Answer::TerminalRefusalNotFound;
            }
            Ok(Observation::Missing)
        }
        200 => {
            let mut retained = release.clone();
            // An older replica may have authored the retirement. Recover only
            // the immutable source identity retained before native activation.
            if retained.gateway_source.is_none()
                && let Some(guard)=state.db.collection::<Release>(RELEASES).find_one(doc! {
                    "native_drain_for":&retained.id,"native_binding_id":&retained.binding_id,
                    "owner_user_id":&retained.owner_user_id,"channel_bot_id":&retained.channel_bot_id,
                    "gateway_service_id":&retained.gateway_service_id,"gateway_base_url":&retained.gateway_base_url,
                }).await? {retained.gateway_source=guard.gateway_source;}
            let observed = remote_identity(&retained, &response.body);
            *answer = match &observed {
                Observation::Matching { .. } => Answer::MatchingRecord,
                Observation::Changed { .. } => Answer::DifferentVersion,
                _ => Answer::InvalidResponse,
            };
            Ok(observed)
        }
        401 | 403 => Err(AppError::Forbidden("gateway_authority_refused".into())),
        _ => Err(AppError::OAuthAuthorityUnavailable),
    }
}

/// CMA's record-store fence checks the UUID/owner independently of the current
/// CMA origin and refuses retained records or pending CREATE. Legacy gateways
/// without this explicit contract leave the obligation unresolved.
async fn fence_refused_create(
    state: &AppState,
    release: &Release,
    answer: &mut Answer,
) -> AppResult<bool> {
    let bearer = gateway::creator_bearer(state, &release.owner_user_id)?;
    let capability = gateway::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::GET,
        "/channel-records/cancel-create-capability",
        &bearer,
        None,
        None,
    )
    .await;
    *answer = Answer::from_response(&capability);
    let capability = capability?;
    if capability.status != 200 || capability.body["contract_version"].as_u64() != Some(1) {
        return Ok(false);
    }
    admit(&state.db, release).await?;
    if !destination(state, release).await? {
        return Ok(false);
    }
    let record = release.record_id.as_deref().ok_or_else(conflict)?;
    let receipt = gateway::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::POST,
        &format!("/channel-records/{}/cancel-create", encoded(record)),
        &bearer,
        None,
        None,
    )
    .await;
    *answer = Answer::from_response(&receipt);
    let receipt = receipt?;
    let body = &receipt.body;
    let valid = receipt.status == 200
        && body["contract_version"].as_u64() == Some(1)
        && body["status"] == "creation_fenced_absent"
        && body["record_id"] == record
        && body["owner"]["issuer"] == release.creator_issuer
        && body["owner"]["kind"] == "human"
        && body["owner"]["subject"] == release.owner_user_id
        && body["provider"]["slug"] == "nyxbot"
        && body["provider"]["binding_id"] == release.binding_id;
    if valid {
        *answer = Answer::CreateFencedAbsent;
    } else if receipt.status == 200 {
        *answer = Answer::InvalidResponse;
    } else if receipt.status == 409 {
        *answer = Answer::RequestRefused;
    }
    Ok(valid)
}

pub(crate) async fn execute(state: &AppState, release: Release) -> AppResult<bool> {
    let ticket = state.shutdown.register_release(super::shutdown::Release {
        safe_after_stop: false,
        db: state.db.clone(), collection: RELEASES,
        filter: doc! {"_id": &release.id, "claim_id": &release.claim_id, "revision": release.revision, "state": "due"},
        update: doc! {"$set": {"lease_until": bson::DateTime::from_millis(0)}},
    });
    let mut answer = Answer::NotRequested;
    let result = execute_claimed(state, release.clone(), &mut answer).await;
    if result.is_err() {
        // A diagnostic failure cannot replace the original worker failure.
        record_escaped_failure(state, &release, answer).await;
    }
    if result.is_ok() {
        ticket.completed();
    }
    result
}

async fn record_escaped_failure(state: &AppState, release: &Release, answer: Answer) {
    let diagnostic: AppResult<()> = async {
        if let Some(current) = state
            .db
            .collection::<Release>(RELEASES)
            .find_one(doc! {
                "_id":&release.id,"claim_id":&release.claim_id,"state":"due",
                "$expr":{"$gt":["$lease_until","$$NOW"]},
            })
            .await?
        {
            transition(
                &state.db,
                &current,
                ReleaseState::Due,
                "release_attempt_failed",
                None,
                answer,
            )
            .await?;
        }
        Ok(())
    }
    .await;
    if diagnostic.is_err() {
        tracing::warn!(obligation_id=%release.id, channel_id=%release.channel_id,
            code="release_diagnostic_failed", "Gateway release diagnostic deferred");
    }
}

async fn execute_claimed(
    state: &AppState,
    mut release: Release,
    last_answer: &mut Answer,
) -> AppResult<bool> {
    let (observation, answer) = observe_with_answer(state, &release).await;
    *last_answer = answer;
    let observation = match observation {
        Ok(observation) => observation,
        Err(error) => {
            let auth = matches!(error, AppError::Forbidden(_));
            let old = release
                .due_at
                .is_some_and(|t| Utc::now() - t >= Duration::hours(UNCERTAIN_HOURS));
            transition(
                &state.db,
                &release,
                if auth && old {
                    ReleaseState::ReviewRequired
                } else {
                    ReleaseState::Due
                },
                if auth {
                    "gateway_authority_refused"
                } else {
                    "gateway_unavailable"
                },
                None,
                answer,
            )
            .await?;
            return Ok(false);
        }
    };
    match observation {
        Observation::Missing => {
            // A known remote identity can be conclusively absent. An uncertain
            // dispatch's 404 is only an observation and never proves no create.
            let fenced_absent = if matches!(answer, Answer::TerminalRefusalNotFound) {
                fence_refused_create(state, &release, last_answer).await?
            } else {
                false
            };
            if release.gateway_channel_id.is_some() || fenced_absent {
                return transition(
                    &state.db,
                    &release,
                    ReleaseState::Settled,
                    "missing",
                    None,
                    *last_answer,
                )
                .await;
            }
            let expired = release
                .dispatch_started_at
                .is_some_and(|t| Utc::now() - t >= Duration::hours(UNCERTAIN_HOURS));
            transition(
                &state.db,
                &release,
                if expired {
                    ReleaseState::ReviewRequired
                } else {
                    ReleaseState::Due
                },
                if expired {
                    "create_outcome_unconfirmed"
                } else {
                    "create_not_observed"
                },
                None,
                *last_answer,
            )
            .await?;
            Ok(false)
        }
        Observation::Matching {
            channel_id,
            version,
        } => {
            if release.gateway_channel_id.is_none() {
                let changed=state.db.collection::<Release>(RELEASES).find_one_and_update(claim_fence(&release),doc! {
                    "$set":{"gateway_channel_id":&channel_id,"expected_version":version},"$inc":{"revision":1_i64}})
                    .return_document(ReturnDocument::After).await?;
                let Some(updated) = changed else {
                    return Ok(false);
                };
                release = updated;
            }
            admit(&state.db, &release).await?;
            if !destination(state, &release).await? {
                transition(
                    &state.db,
                    &release,
                    ReleaseState::ReviewRequired,
                    "gateway_destination_changed",
                    None,
                    answer,
                )
                .await?;
                return Ok(false);
            }
            let bearer = gateway::creator_bearer(state, &release.owner_user_id)?;
            let response = gateway::gateway_call_at_base(
                &release.gateway_base_url,
                reqwest::Method::DELETE,
                &format!(
                    "/channels/{}?expected_version={}",
                    encoded(&channel_id),
                    release.expected_version.ok_or_else(conflict)?
                ),
                &bearer,
                None,
                None,
            )
            .await;
            *last_answer = Answer::from_response(&response);
            match response {
                Ok(r) if matches!(r.status, 200 | 204 | 404) => {
                    transition(
                        &state.db,
                        &release,
                        ReleaseState::Settled,
                        "released",
                        Some(version),
                        Answer::from_response(&Ok(r)),
                    )
                    .await
                }
                Ok(r)
                    if release.platform == "telegram"
                        && ((r.status == 400 && gateway::unknown_nyxbot_provider(&r.body))
                            || (r.status == 409
                                && known_provider_setup_failure(&state.db, &release).await?)) =>
                {
                    transition(
                        &state.db,
                        &release,
                        ReleaseState::ReviewRequired,
                        "gateway_provider_setup_required",
                        Some(version),
                        Answer::RequestRefused,
                    )
                    .await?;
                    Ok(false)
                }
                Ok(r)
                    if release.platform == "telegram"
                        && r.status == 409
                        && r.body["code"] == "conflict"
                        && r.body["detail"].as_str()
                            == Some(
                                format!("expected version {version}, actual Some({version})")
                                    .as_str(),
                            ) =>
                {
                    transition(
                        &state.db,
                        &release,
                        ReleaseState::ReviewRequired,
                        "gateway_setup_custody_required",
                        Some(version),
                        Answer::RequestRefused,
                    )
                    .await?;
                    Ok(false)
                }
                Ok(r) if r.status == 409 => {
                    transition(
                        &state.db,
                        &release,
                        ReleaseState::ReviewRequired,
                        "remote_version_changed",
                        None,
                        Answer::DifferentVersion,
                    )
                    .await?;
                    Ok(false)
                }
                result => {
                    let answer = Answer::from_response(&result);
                    let refused = result.as_ref().is_ok_and(|r| matches!(r.status, 401 | 403));
                    let expired = release
                        .due_at
                        .is_some_and(|at| Utc::now() - at >= Duration::hours(UNCERTAIN_HOURS));
                    transition(
                        &state.db,
                        &release,
                        if refused && expired {
                            ReleaseState::ReviewRequired
                        } else {
                            ReleaseState::Due
                        },
                        if refused {
                            "gateway_authority_refused"
                        } else {
                            "release_unconfirmed"
                        },
                        None,
                        answer,
                    )
                    .await?;
                    Ok(false)
                }
            }
        }
        other => {
            let (code, version) = match other {
                Observation::Changed { version } => ("remote_version_changed", version),
                Observation::LiveReference => ("live_reference", None),
                Observation::DestinationChanged => ("gateway_destination_changed", None),
                Observation::OwnerUnavailable => ("owner_authority_unavailable", None),
                _ => ("remote_identity_invalid", None),
            };
            transition(
                &state.db,
                &release,
                ReleaseState::ReviewRequired,
                code,
                version,
                answer,
            )
            .await?;
            Ok(false)
        }
    }
}

pub(crate) async fn try_inline(state: &AppState, ids: &[String]) -> bool {
    let mut released = true;
    for id in ids {
        match claim(&state.db, Some(id)).await {
            Ok(Some(release)) => released &= execute(state, release).await.unwrap_or(false),
            Ok(None) => {
                // Preservation settles responsibility without confirming release.
                released &= state
                    .db
                    .collection::<Release>(RELEASES)
                    .find_one(doc! {"_id":id,"state":"settled","resolution":{"$in":accepted_resolutions_bson()}})
                    .await
                    .ok()
                    .flatten()
                    .is_some()
            }
            Err(_) => released = false,
        }
    }
    released
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetiredAcknowledgement {
    NotApplicable,
    Acknowledged,
    ConflictingLiveReference,
    StorageUnavailable,
}

pub(crate) async fn acknowledge_retired(
    state: &AppState,
    raw: &str,
    binding: &str,
) -> RetiredAcknowledgement {
    match retired_proof(state, raw, binding).await {
        Ok(outcome) => outcome,
        Err(_) => RetiredAcknowledgement::StorageUnavailable,
    }
}

async fn retired_proof(
    state: &AppState,
    raw: &str,
    binding: &str,
) -> AppResult<RetiredAcknowledgement> {
    let db = &state.db;
    let hash = crate::crypto::token::hash_token(raw);
    let Some(key) = db
        .collection::<ApiKey>(KEYS)
        .find_one(doc! {"key_hash":hash})
        .await?
    else {
        return Ok(RetiredAcknowledgement::NotApplicable);
    };
    if db
        .collection::<Document>(KEYS)
        .find_one(doc! {"rotation_predecessor_id":&key.id})
        .await?
        .is_some()
    {
        return Ok(RetiredAcknowledgement::NotApplicable);
    }
    if let Some(release) = db
        .collection::<Release>(RELEASES)
        .find_one(
            doc! {"agent_api_key_id":&key.id,"owner_user_id":&key.user_id,
            "binding_id":binding,"state":{"$in":["due","review_required","settled"]}},
        )
        .await?
    {
        return Ok(if live_reference(db, &release).await? {
            RetiredAcknowledgement::ConflictingLiveReference
        } else {
            RetiredAcknowledgement::Acknowledged
        });
    }
    if let Some(outcome) =
        super::platform_entry_gateway_service::acknowledge_retired_binding(db, &key, binding)
            .await?
    {
        return Ok(outcome);
    }
    let cleanup = db.collection::<crate::models::platform_bot_config::PlatformBotCleanup>(
        crate::models::platform_bot_config::CLEANUP_COLLECTION,
    );
    let mut task=cleanup.find_one(doc! {"kind":"gateway","owner_user_id":&key.user_id,"agent_api_key_id":&key.id,"binding_id":binding}).await?;
    if task.is_none() && let Some(retired)=db.collection::<NyxbotChannel>(CHANNELS).find_one(doc! {
        "agent_api_key_id":&key.id,"user_id":&key.user_id,"binding_id":binding,"status":{"$nin":["pending","active"]},"last_error":"platform_conversion"}).await? {
        task=cleanup.find_one(doc! {"kind":"gateway","owner_user_id":&key.user_id,"resource_id":&retired.id,"agent_api_key_id":bson::Bson::Null}).await?;
    }
    if let Some(task) = task {
        let proof = super::platform_bot_config_service::retired_gateway_proof(db, &task).await?;
        if proof
            .as_ref()
            .is_some_and(|(agent, bound)| agent == &key.id && bound == binding)
        {
            let live=db.collection::<Document>(CHANNELS).find_one(doc! {"status":{"$in":["pending","active"]},"$or":[
                {"agent_api_key_id":&key.id},{"pending_agent_api_key_id":&key.id},{"binding_id":binding}]}).await?.is_some();
            return Ok(if live {
                RetiredAcknowledgement::ConflictingLiveReference
            } else {
                RetiredAcknowledgement::Acknowledged
            });
        }
    }
    Ok(RetiredAcknowledgement::NotApplicable)
}

/// Remote DELETE does not synchronously join CMA's socket worker. Wait beyond
/// its 30s lease, 15s renewal timeout and worker shutdown budget. An unresolved
/// delete has no deadline and continues blocking every replica's IDENTIFY.
pub(crate) async fn settle_native_drains(db: &Database) -> AppResult<()> {
    let guards: Vec<Document> = db
        .collection(RELEASES)
        .find(doc! {"state":"review_required","native_drain_for":{"$type":"string"}})
        .sort(doc! {"native_checked_at":1})
        .limit(32)
        .await?
        .try_collect()
        .await?;
    for guard in guards {
        db.collection::<Document>(RELEASES)
            .update_one(
                doc! {"_id":guard.get("_id").cloned().ok_or_else(conflict)?},
                doc! {"$set":{"native_checked_at":bson::DateTime::now()}},
            )
            .await?;
        let release = guard.get_str("native_drain_for").map_err(|_| conflict())?;
        let Some(done) = db
            .collection::<Release>(RELEASES)
            .find_one(doc! {"_id":release,"state":"settled",
            "resolution":{"$in":accepted_resolutions_bson()}})
            .await?
        else {
            recovery::record_guard_deferred(db, &guard).await;
            continue;
        };
        if done.settled_at.is_none() {
            recovery::record_guard_deferred(db, &guard).await;
            continue;
        }
        let fence = doc! {"_id":guard.get_str("_id").map_err(|_|conflict())?,"state":"review_required","native_drain_for":release};
        // Server time, persisted once: clock skew or a restarted observer cannot
        // shorten the post-delete drain. Old writers need not know this field.
        db.collection::<Document>(RELEASES).update_one(fence.clone(),vec![doc! {"$set":{
            "native_not_before":{"$ifNull":["$native_not_before",{"$dateAdd":{"startDate":"$$NOW","unit":"second","amount":90}}]},
        }}]).await?;
        let mut due = fence;
        due.insert("$expr", doc! {"$lte":["$native_not_before","$$NOW"]});
        let db = db.clone();
        let mut session = db.client().start_session().await?;
        session.start_transaction().and_run2(async move |session| {
            let work:AppResult<()> = async {
                if db.collection::<Document>(RELEASES).update_one(due.clone(),vec![doc! {"$set":{
                    "state":"settled","resolution":"released","settled_at":"$$NOW",
                }}]).session(&mut *session).await?.modified_count != 1 {return Ok(());}
                let bot_id = guard.get_str("channel_bot_id").map_err(|_| conflict())?;
                let released=super::discord_gateway::transport::gateway_released_in_session(
                    &db,bot_id,session).await?;
                // A pre-native writer can swap to direct without clearing
                // fields it does not know. The same transaction that releases
                // ingress clears that captured source, so a crash cannot leave
                // the relay's async/media paths using stale native metadata.
                db.collection::<Document>(CHANNELS).update_one(doc! {
                    "_id":guard.get_str("channel_id").map_err(|_|conflict())?,"transport":"direct",
                    "pending_agent_api_key_id":bson::Bson::Null,"pending_route_api_key_id":bson::Bson::Null,
                    "gateway_setup_release_id":bson::Bson::Null,
                    "$or":[
                        {"gateway_source":guard.get("gateway_source").cloned().ok_or_else(conflict)?},
                        {"gateway_source":bson::Bson::Null,"gateway_native_activation":{"$in":["relay_draining","gateway_native_draining"]}},
                    ],
                },doc! {"$inc":{"execution_policy_revision":1_i64},"$set":{"gateway_native_activation":if released {"relay_ready"} else {"relay_draining"}},
                    "$unset":{"gateway_source":"","gateway_native_phase":""}}).session(&mut *session).await?;
                // If the user unlinked and relinked this bot during the drain,
                // the new active channel has a different _id than guard.channel_id;
                // clear its gateway_native_draining marker once all drains settle.
                if released {
                    db.collection::<Document>(CHANNELS).update_one(doc! {
                        "channel_bot_id": bot_id,
                        "status": "active",
                        "transport": "direct",
                        "pending_agent_api_key_id": bson::Bson::Null,
                        "pending_route_api_key_id": bson::Bson::Null,
                        "gateway_setup_release_id": bson::Bson::Null,
                        "gateway_source": bson::Bson::Null,
                        "gateway_native_activation": "gateway_native_draining",
                    }, doc! {
                        "$inc": {"execution_policy_revision": 1_i64},
                        "$set": {"gateway_native_activation": "relay_ready"},
                    }).session(&mut *session).await?;
                }
                Ok(())
            }.await;
            transactions::transaction_result(work)
        }).await.map_err(transactions::map_transaction_error)?;
    }
    Ok(())
}

pub(crate) async fn sweep(state: &AppState) -> AppResult<()> {
    // One bounded org-access restoration candidate shares this leased pass;
    // remote gateway release/drain work remains authoritative.
    if restore_org_access_step(state.clone()).await.is_err() {
        tracing::debug!("org channel restoration deferred");
    }
    if repair_stale_bindings_sweep(state).await.is_err() {
        tracing::warn!(
            code = "gateway_binding_repair_scan_failed",
            "Gateway binding repair scan deferred"
        );
    }
    repair_direct_attempts(state).await?;
    settle_native_drains(&state.db).await?;
    let stale: Vec<Release> = state
        .db
        .collection(RELEASES)
        .find(doc! {"state":"provisional","$expr":{"$lte":["$provisional_expires_at","$$NOW"]}})
        .sort(doc! {"provisional_expires_at":1,"_id":1})
        .limit(10)
        .await?
        .try_collect()
        .await?;
    let remaining = 10_usize.saturating_sub(stale.len());
    for row in stale {
        retire_attempt(state, &row.id, ReleaseReason::StaleSetup).await?;
    }
    // Stale setup retirement can itself make a release due.
    let attempts = release_attempts(&state.db, remaining).await;
    let results: Vec<_> = futures::stream::iter(0..attempts)
        .map(|_| async {
            let Some(_work) = state.shutdown.background() else {
                return Ok(());
            };
            match claim(&state.db, None).await? {
                Some(row) => execute(state, row).await.map(|_| ()),
                None => Ok(()),
            }
        })
        .buffer_unordered(2)
        .collect()
        .await;
    for result in results {
        result?;
    }
    reconcile_step(state).await?;
    // Discord review recovery is best effort and must not starve the existing
    // stale, due, or reconciliation stages when one parked row is unhealthy.
    recovery::sweep(state).await;
    Ok(())
}

pub(crate) fn spawn_worker(
    state: AppState,
    transport: &'static dyn super::nyxbot_channel_connection_service::ConnectionTransport,
) -> tokio::task::JoinHandle<()> {
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::GatewayRelease, async move {
        let mut host_move = super::nyxbot_gateway_host_move::Reconciler::default();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let Some(_work) = state.shutdown.tick(&mut tick).await else {
                break;
            };
            // The first tick runs immediately, inside this spawned task. Never
            // block boot; reconcile before release destination validation.
            if host_move.tick(&state).await.is_err() {
                tracing::warn!("Gateway host reconciliation deferred");
            }
            if sweep(&state).await.is_err() {
                tracing::debug!("Gateway release maintenance deferred");
            }
            if Box::pin(super::nyxbot_channel_connection_service::retry_transfers(
                &state, transport,
            ))
            .await
            .is_err()
            {
                tracing::warn!("Specialist channel maintenance deferred");
            }
        }
    })
}

pub(crate) async fn reconcile_step(state: &AppState) -> AppResult<()> {
    let Some(_work) = state.shutdown.background() else {
        return Ok(());
    };
    let db = &state.db;
    db.collection::<Document>(MIGRATIONS).update_one(doc! {"_id":RECONCILE_ID},doc! {"$setOnInsert":{"last_id":bson::Bson::Null,"claim_id":bson::Bson::Null,
        "lease_until":bson::Bson::Null,"pass_started_at":bson::Bson::Null,"pass_completed_at":bson::Bson::Null}}).upsert(true).await?;
    let claim_id = Uuid::new_v4().to_string();
    let cursor=db.collection::<ReleaseReconcileCursor>(MIGRATIONS).find_one_and_update(doc! {"_id":RECONCILE_ID,"$expr":{"$and":[
        {"$lte":[{"$ifNull":["$lease_until",bson::DateTime::from_millis(0)]},"$$NOW"]},
        {"$or":[{"$ne":["$last_id",bson::Bson::Null]},{"$lte":[{"$ifNull":["$pass_completed_at",bson::DateTime::from_millis(0)]},
            {"$dateSubtract":{"startDate":"$$NOW","unit":"hour","amount":1_i64}}]}]}]}},
        vec![doc! {"$set":{"claim_id":&claim_id,"lease_until":{"$dateAdd":{"startDate":"$$NOW","unit":"second","amount":120_i64}},
            "pass_started_at":{"$cond":[{"$eq":["$last_id",bson::Bson::Null]},"$$NOW","$pass_started_at"]}}}])
        .return_document(ReturnDocument::After).await?;
    let Some(cursor) = cursor else {
        return Ok(());
    };
    let ticket = state.shutdown.register_release(super::shutdown::Release {
        safe_after_stop: false,
        db: db.clone(),
        collection: MIGRATIONS,
        filter: doc! {"_id": RECONCILE_ID, "claim_id": &claim_id},
        update: doc! {"$set": {"lease_until": bson::DateTime::from_millis(0), "claim_id": null}},
    });
    let filter = doc! {"_id":{"$gt":cursor.last_id.as_deref().unwrap_or("")},"status":{"$nin":["pending","active"]},
    "$or":[{"gateway_channel_id":{"$type":"string"}},{"gateway_record_id":{"$type":"string"}}]};
    let rows: Vec<NyxbotChannel> = db
        .collection(CHANNELS)
        .find(filter)
        .sort(doc! {"_id":1})
        .limit(100)
        .await?
        .try_collect()
        .await?;
    for candidate in &rows {
        let state = state.clone();
        let candidate = candidate.clone();
        let db = state.db.clone();
        let mut session = db.client().start_session().await?;
        session
            .start_transaction()
            .and_run2(async move |session| {
                let work: AppResult<_> = async {
                    if let Some(row) = db
                        .collection::<NyxbotChannel>(CHANNELS)
                        .find_one(doc! {"_id":&candidate.id,"status":{"$nin":["pending","active"]}})
                        .session(&mut *session)
                        .await?
                    {
                        if row.gateway_channel_id.is_none() && row.gateway_record_id.is_none() {
                            return Ok(());
                        }
                        let mut check =
                            new_release(&state, &row, row.gateway_record_id.clone()).await?;
                        check.gateway_channel_id = row.gateway_channel_id.clone();
                        check.binding_id = row.binding_id.clone().unwrap_or_default();
                        if db
                            .collection::<Document>(CHANNELS)
                            .find_one(live_filter(&check))
                            .session(&mut *session)
                            .await?
                            .is_none()
                        {
                            retire_in_session(&state, &row, ReleaseReason::Reconcile, session)
                                .await?;
                        }
                    }
                    Ok(())
                }
                .await;
                transactions::transaction_result(work)
            })
            .await
            .map_err(transactions::map_transaction_error)?;
    }
    let state = state.clone();
    let db = state.db.clone();
    let last = rows.last().map(|r| r.id.clone());
    let complete = rows.len() < 100;
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            let mut set=doc! {"last_id":if complete {None} else {last.clone()},"claim_id":bson::Bson::Null,"lease_until":bson::Bson::Null};
            if complete {set.insert("pass_completed_at",bson::DateTime::now());}
            if db.collection::<Document>(MIGRATIONS).update_one(doc! {"_id":RECONCILE_ID,"claim_id":&claim_id,"$expr":{"$gt":["$lease_until","$$NOW"]}},
                doc! {"$set":set}).session(&mut *session).await?.matched_count!=1 {return Err(conflict());}
            if complete {audit(&db,session,"system","nyxbot_gateway_release_reconcile_pass_completed",json!({"pass_started_at":cursor.pass_started_at})).await?;}
            Ok(())
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)?;
    ticket.completed();
    Ok(())
}

pub(crate) async fn not_created(db: &Database, release: &Release) -> AppResult<()> {
    let db = db.clone();
    let release = release.clone();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            if db.collection::<Release>(RELEASES).update_one(setup_fence(&release),doc! {"$set":{"state":"settled","resolution":"not_created","settled_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()},"$inc":{"revision":1_i64}})
                .session(&mut *session).await?.matched_count!=1 {return Err(conflict());}
            audit(&db,session,&release.owner_user_id,"nyxbot_gateway_release_settled",json!({"obligation_id":release.id,"channel_id":release.channel_id,"resolution":"not_created"})).await
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)
}

pub(crate) async fn fallback(
    state: &AppState,
    row: &NyxbotChannel,
    next_key: &str,
) -> AppResult<Vec<String>> {
    let state = state.clone();
    let db = state.db.clone();
    let row = row.clone();
    let next_key = next_key.to_owned();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            let current=db.collection::<NyxbotChannel>(CHANNELS).find_one(doc! {"_id":&row.id,"status":"pending","transport":"gateway","route_api_key_id":&row.route_api_key_id})
                .session(&mut *session).await?.ok_or_else(conflict)?;
            let ids=retire_in_session(&state,&current,ReleaseReason::Fallback,session).await?;
            for key in [Some(current.route_api_key_id.as_str()),current.pending_route_api_key_id.as_deref()].into_iter().flatten() {
                super::channel_routing_service::retire_key_routes_in_session(&db,bot_owner(&current),&current.channel_bot_id,key,session).await?;
                revoke_in_session(&db,bot_owner(&current),key,session).await?;
            }
            if let Some(key)=current.agent_api_key_id.as_deref() {revoke_in_session(&db,&current.user_id,key,session).await?;}
            super::channel_routing_service::fence_route_key(&db,&next_key,session).await?;
            db.collection::<Document>(CHANNELS).update_one(doc! {"_id":&current.id,"status":"pending"},doc! {
                "$inc":{"execution_policy_revision":1_i64},"$set":{"transport":"direct","route_api_key_id":&next_key,"gateway_no_progress":false,"gateway_fallback_at":bson::DateTime::now()},
                "$unset":{"gateway_setup_release_id":"","agent_api_key_id":"","agent_key_ciphertext":"",crate::services::nyxbot_channel_key::VERSION_PATH:"","gateway_channel_id":"","gateway_record_id":"","gateway_version":"","binding_id":"","gateway_bot_id":"","gateway_source":"","gateway_native_phase":""}})
                .session(&mut *session).await?;
            Ok(ids)
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)
}

pub(crate) async fn retire_pending(state: &AppState, row: &NyxbotChannel) -> AppResult<()> {
    retire_pending_with_reason(state, row, ReleaseReason::StaleSetup).await
}

async fn retire_pending_with_reason(
    state: &AppState,
    row: &NyxbotChannel,
    reason: ReleaseReason,
) -> AppResult<()> {
    if let Some(id) = &row.gateway_setup_release_id {
        return retire_attempt(state, id, reason).await;
    }
    let db = state.db.clone();
    let row = row.clone();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let work:AppResult<_>=Box::pin(async {
            if db.collection::<Document>(CHANNELS).update_one(doc! {"_id":&row.id,"transport":&row.transport,"status":"active",
                "pending_agent_api_key_id":&row.pending_agent_api_key_id,"pending_route_api_key_id":&row.pending_route_api_key_id,"gateway_setup_release_id":bson::Bson::Null},
                {
                    let mut unset=doc! {"pending_agent_api_key_id":"","pending_route_api_key_id":""};
                    if row.transport=="direct" {unset.extend(doc! {"gateway_source":"","gateway_native_phase":"","binding_id":""});}
                    doc! {"$inc":{"execution_policy_revision":1_i64},"$unset":unset}
                }).session(&mut *session).await?.matched_count!=1 {return Ok(());}
            if let Some(key)=row.pending_agent_api_key_id.as_deref() {revoke_in_session(&db,&row.user_id,key,session).await?;}
            if let Some(key)=row.pending_route_api_key_id.as_deref() {revoke_in_session(&db,bot_owner(&row),key,session).await?;}
            Ok(())
        }).await;transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)
}

/// Immediate cleanup may not retire a newer move or an adopted gateway route.
pub(crate) async fn retire_failed_move(
    state: &AppState,
    row: &NyxbotChannel,
    agent: &str,
    route: &str,
) -> AppResult<()> {
    if let Some(current)=state.db.collection::<NyxbotChannel>(CHANNELS).find_one(doc! {
        "_id":&row.id,"status":"active","transport":"direct","route_api_key_id":&row.route_api_key_id,
        "pending_agent_api_key_id":agent,"pending_route_api_key_id":route,
    }).await? {
        retire_pending_with_reason(state,&current,ReleaseReason::SetupFailed).await?;
    }
    Ok(())
}

/// Bounded rotating repair of legacy/crashed local attempts. Remote uncertainty
/// remains represented by the existing release/drain rows on every replica.
pub(crate) async fn repair_direct_attempts(state: &AppState) -> AppResult<()> {
    let rows:Vec<NyxbotChannel>=state.db.collection(CHANNELS).find(doc! {
        "platform":"discord","status":"active","transport":"direct",
        "$or":[{"pending_agent_api_key_id":{"$type":"string"}},
            {"pending_route_api_key_id":{"$type":"string"}},{"gateway_setup_release_id":{"$type":"string"}}],
        "$expr":{"$lte":[{"$ifNull":["$gateway_attempted_at","$updated_at"]},
            {"$dateSubtract":{"startDate":"$$NOW","unit":"minute","amount":SETUP_MINUTES}}]},
    }).sort(doc! {"gateway_repair_checked_at":1,"_id":1}).limit(10).await?.try_collect().await?;
    for row in rows {
        let Some(_claim) = state.shutdown.background() else {
            break;
        };
        state
            .db
            .collection::<Document>(CHANNELS)
            .update_one(
                doc! {"_id":&row.id},
                doc! {"$set":{"gateway_repair_checked_at":bson::DateTime::now()}},
            )
            .await?;
        retire_pending(state, &row).await?;
    }
    Ok(())
}

pub(crate) fn org_restore_event_qualifies(at: chrono::DateTime<Utc>) -> bool {
    at.timestamp_millis() < ORG_RESTORE_CUTOVER
}

/// Latest matching audit proof. The existing `{event_type, created_at}` index
/// narrows this tens-of-millions-row collection by event type and supplies the
/// descending order; `channel_agent_id` is the residual metadata predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrgRestoreProof {
    Missing,
    BeforeCutover,
    AtOrAfterCutover,
}

pub(crate) async fn org_restore_proof(
    db: &Database,
    channel_agent_id: &str,
) -> AppResult<OrgRestoreProof> {
    let Some(event) = db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .find_one(doc! {
            "event_type": "nyxbot_channel_org_access_lost",
            "event_data.channel_agent_id": channel_agent_id,
        })
        .sort(doc! {"created_at": -1})
        .projection(doc! {"created_at": 1})
        .hint(mongodb::options::Hint::Name(
            "event_type_1_created_at_-1".to_owned(),
        ))
        .await?
    else {
        return Ok(OrgRestoreProof::Missing);
    };
    Ok(event
        .get_datetime("created_at")
        .ok()
        .map(|at| {
            if org_restore_event_qualifies(at.to_chrono()) {
                OrgRestoreProof::BeforeCutover
            } else {
                OrgRestoreProof::AtOrAfterCutover
            }
        })
        .unwrap_or(OrgRestoreProof::AtOrAfterCutover))
}

pub(crate) async fn has_old_org_restore_proof(
    db: &Database,
    channel_agent_id: &str,
) -> AppResult<bool> {
    Ok(org_restore_proof(db, channel_agent_id).await? == OrgRestoreProof::BeforeCutover)
}

fn org_restore_retry_delay(attempt: i32) -> Duration {
    match attempt {
        0 | 1 => Duration::minutes(1),
        2 => Duration::minutes(5),
        3 => Duration::minutes(15),
        4 => Duration::hours(1),
        _ => Duration::hours(6),
    }
}

pub(crate) async fn claim_org_restore_candidate(
    db: &Database,
) -> AppResult<Option<(NyxbotChannel, String)>> {
    // Completion must never undo a later manual disconnect when a newer rule
    // revisits previously disqualified predecessors.
    let now = bson::DateTime::now();
    let Some(candidate) = db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {
            "status": "failed",
            "last_error": "org_access_lost",
            "org_restore_last_reason": {"$ne": "restored"},
            "org_specialist.version": 1,
            "$or": [
                {"org_restore_rule_version": {"$lt": ORG_RESTORE_RULE_VERSION}},
                {"org_restore_next_attempt_at": null},
                {"org_restore_next_attempt_at": {"$lte": &now}},
            ],
        })
        .hint(mongodb::options::Hint::Name(
            "org_access_restore_candidates".to_owned(),
        ))
        // The partial candidate index supplies a bounded first eligible row;
        // a live-binding fence decides any duplicate predecessor race.
        .await?
    else {
        return Ok(None);
    };
    let claim_id = Uuid::new_v4().to_string();
    let lease_until =
        bson::DateTime::from_chrono(Utc::now() + Duration::seconds(ORG_RESTORE_LEASE_SECONDS));
    let claimed = db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one_and_update(
            doc! {
                "_id": &candidate.id,
                "status": "failed",
                "last_error": "org_access_lost",
                "org_restore_last_reason": {"$ne": "restored"},
                "$and": [
                    {"$or": [
                        {"org_restore_claim_id": null},
                        {"org_restore_lease_until": {"$lte": &now}},
                        {"org_restore_lease_until": null},
                    ]},
                    {"$or": [
                        {"org_restore_rule_version": {"$lt": ORG_RESTORE_RULE_VERSION}},
                        {"org_restore_next_attempt_at": null},
                        {"org_restore_next_attempt_at": {"$lte": &now}},
                    ]},
                ],
            },
            doc! {"$set": {
                "org_restore_claim_id": &claim_id,
                "org_restore_lease_until": lease_until,
            }},
        )
        .return_document(ReturnDocument::After)
        .await?;
    Ok(claimed.map(|row| (row, claim_id)))
}

async fn finish_org_restore_disqualified(
    state: &AppState,
    row: &NyxbotChannel,
    claim_id: &str,
    reason: &str,
) -> AppResult<()> {
    let db = state.db.clone();
    let row = row.clone();
    let claim_id = claim_id.to_owned();
    let reason = reason.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let db = db.clone();
            let row = row.clone();
            let claim_id = claim_id.clone();
            let reason = reason.clone();
            let work: AppResult<()> = Box::pin(async move {
                let current = db
                    .collection::<NyxbotChannel>(CHANNELS)
                    .find_one(doc! {"_id": &row.id, "org_restore_claim_id": &claim_id})
                    .session(&mut *session)
                    .await?;
                let Some(current) = current else { return Ok(()) };
                db.collection::<Document>(CHANNELS)
                    .update_one(
                        doc! {"_id": &row.id, "org_restore_claim_id": &claim_id},
                        doc! {"$set": {
                            "org_restore_next_attempt_at": bson::DateTime::from_chrono(Utc::now() + Duration::days(ORG_RESTORE_RETRY_CAP_DAYS)),
                            "org_restore_rule_version": ORG_RESTORE_RULE_VERSION,
                            "org_restore_last_reason": &reason,
                            "org_restore_claim_id": bson::Bson::Null,
                            "org_restore_lease_until": bson::Bson::Null,
                        }},
                    )
                    .session(&mut *session)
                    .await?;
                if current.org_restore_last_reason.as_deref() != Some(reason.as_str()) {
                    audit(
                        &db,
                        session,
                        &current.user_id,
                        "nyxbot_channel_org_access_restoration",
                        json!({
                            "outcome": "disqualified",
                            "reason": &reason,
                            "channel_agent_id": &current.id,
                            "predecessor_channel_id": &current.id,
                            "channel_bot_id": &current.channel_bot_id,
                            "org_id": current.bot_owner_id,
                            "specialist_id": current.agent_id,
                            "platform": &current.platform,
                            "guest_enabled": current.org_specialist.as_ref().is_some_and(|b| b.guests.enabled),
                        }),
                    )
                    .await?;
                }
                Ok(())
            })
            .await;
            transactions::transaction_result(work)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

pub(crate) async fn defer_org_restore_unavailable(
    db: &Database,
    row: &NyxbotChannel,
    claim_id: &str,
    reason: &str,
) -> AppResult<()> {
    db.collection::<Document>(CHANNELS)
        .update_one(
            doc! {"_id": &row.id, "org_restore_claim_id": claim_id},
            doc! {"$set": {
                "org_restore_next_attempt_at": bson::DateTime::from_chrono(Utc::now() + Duration::minutes(1)),
                "org_restore_rule_version": ORG_RESTORE_RULE_VERSION,
                "org_restore_last_reason": reason,
                "org_restore_claim_id": bson::Bson::Null,
                "org_restore_lease_until": bson::Bson::Null,
            }},
        )
        .await?;
    Ok(())
}

pub(crate) async fn finish_org_restore_failure(
    state: &AppState,
    row: &NyxbotChannel,
    claim_id: &str,
    reason: &str,
) -> AppResult<()> {
    let db = state.db.clone();
    let row = row.clone();
    let reason = reason.to_owned();
    let claim_id = claim_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let db = db.clone();
            let row = row.clone();
            let reason = reason.clone();
            let claim_id = claim_id.clone();
            let work: AppResult<()> = Box::pin(async move {
                let current = db
                    .collection::<NyxbotChannel>(CHANNELS)
                    .find_one(doc! {"_id": &row.id, "org_restore_claim_id": &claim_id})
                    .session(&mut *session)
                    .await?;
                let Some(current) = current else { return Ok(()) };
                let attempt = current.org_restore_attempts + 1;
                let next = bson::DateTime::from_chrono(Utc::now() + org_restore_retry_delay(attempt));
                db.collection::<Document>(CHANNELS)
                    .update_one(
                        doc! {"_id": &row.id, "org_restore_claim_id": &claim_id},
                        doc! {"$set": {
                            "org_restore_next_attempt_at": next,
                            "org_restore_rule_version": ORG_RESTORE_RULE_VERSION,
                            "org_restore_last_reason": &reason,
                            "org_restore_claim_id": bson::Bson::Null,
                            "org_restore_lease_until": bson::Bson::Null,
                        }, "$inc": {"org_restore_attempts": 1_i64}},
                    )
                    .session(&mut *session)
                    .await?;
                if current.org_restore_last_reason.as_deref() != Some(reason.as_str()) {
                    audit(
                        &db,
                        session,
                        &current.user_id,
                        "nyxbot_channel_org_access_restoration",
                        json!({
                            "outcome": "failed",
                            "reason": &reason,
                            "channel_agent_id": &current.id,
                            "predecessor_channel_id": &current.id,
                            "channel_bot_id": &current.channel_bot_id,
                            "org_id": current.bot_owner_id,
                            "specialist_id": current.agent_id,
                            "platform": &current.platform,
                            "guest_enabled": current.org_specialist.as_ref().is_some_and(|b| b.guests.enabled),
                        }),
                    )
                    .await?;
                }
                Ok(())
            })
            .await;
            transactions::transaction_result(work)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

async fn finish_org_restore_success(
    state: &AppState,
    predecessor: &NyxbotChannel,
    claim_id: &str,
    restored: &NyxbotChannel,
) -> AppResult<bool> {
    let db = state.db.clone();
    let predecessor = predecessor.clone();
    let restored = restored.clone();
    let claim_id = claim_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let db = db.clone();
            let predecessor = predecessor.clone();
            let restored = restored.clone();
            let claim_id = claim_id.clone();
            let work: AppResult<bool> = Box::pin(async move {
                // The predecessor lease may have expired while the gateway was
                // rebuilding. The activated row's exact claim identifies the
                // winner, even if a later claimant deferred on that pending row.
                // Clearing this claim in the audit transaction makes completion
                // and its transition notice occur once.
                if db.collection::<NyxbotChannel>(CHANNELS)
                    .find_one(doc! {"_id": &restored.id, "status": "active",
                        "org_restore_claim_id": &claim_id})
                    .session(&mut *session)
                    .await?
                    .is_none()
                {
                    return Ok(false);
                }
                let current = db
                    .collection::<NyxbotChannel>(CHANNELS)
                    .find_one(doc! {"_id": &predecessor.id})
                    .session(&mut *session)
                    .await?;
                let Some(current) = current else { return Ok(false) };
                let next = bson::DateTime::from_chrono(
                    Utc::now() + Duration::days(ORG_RESTORE_RETRY_CAP_DAYS),
                );
                db.collection::<Document>(CHANNELS)
                    .update_one(
                        doc! {"_id": &current.id},
                        doc! {"$set": {
                            "org_restore_next_attempt_at": next,
                            "org_restore_rule_version": ORG_RESTORE_RULE_VERSION,
                            "org_restore_last_reason": "restored",
                            "org_restore_claim_id": bson::Bson::Null,
                            "org_restore_lease_until": bson::Bson::Null,
                        }},
                    )
                    .session(&mut *session)
                    .await?;
                db.collection::<Document>(CHANNELS)
                    .update_one(
                        doc! {"_id": &restored.id, "org_restore_claim_id": &claim_id},
                        doc! {"$set": {
                            "org_restore_rule_version": ORG_RESTORE_RULE_VERSION,
                            "org_restore_claim_id": bson::Bson::Null,
                            "org_restore_lease_until": bson::Bson::Null,
                        }},
                    )
                    .session(&mut *session)
                    .await?;
                audit(
                    &db,
                    session,
                    &current.user_id,
                    "nyxbot_channel_org_access_restoration",
                    json!({
                        "outcome": "restored",
                        "channel_agent_id": &restored.id,
                        "predecessor_channel_id": &current.id,
                        "channel_bot_id": &restored.channel_bot_id,
                        "org_id": restored.bot_owner_id,
                        "specialist_id": restored.agent_id,
                        "platform": &restored.platform,
                        "guest_enabled": restored.org_specialist.as_ref().is_some_and(|b| b.guests.enabled),
                    }),
                )
                .await?;
                Ok(true)
            })
            .await;
            transactions::transaction_result(work)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

/// One candidate at most per leased maintenance pass. All ordinary request
/// paths remain untouched.
pub(crate) async fn restore_org_access_step(state: AppState) -> AppResult<()> {
    let Some((candidate, claim_id)) = claim_org_restore_candidate(&state.db).await? else {
        return Ok(());
    };
    let proof = org_restore_proof(&state.db, &candidate.id).await?;
    if proof != OrgRestoreProof::BeforeCutover {
        let reason = match proof {
            OrgRestoreProof::Missing => "audit_proof_missing",
            OrgRestoreProof::AtOrAfterCutover => "audit_proof_after_cutover",
            OrgRestoreProof::BeforeCutover => unreachable!(),
        };
        return finish_org_restore_disqualified(&state, &candidate, &claim_id, reason).await;
    }
    match crate::handlers::nyxbot::restore_org_channel(state.clone(), candidate.clone(), &claim_id)
        .await
    {
        Ok(crate::handlers::nyxbot::OrgRestoreOutcome::Disqualified(reason)) => {
            finish_org_restore_disqualified(&state, &candidate, &claim_id, reason).await
        }
        Ok(crate::handlers::nyxbot::OrgRestoreOutcome::Unavailable(reason)) => {
            defer_org_restore_unavailable(&state.db, &candidate, &claim_id, reason).await
        }
        Ok(crate::handlers::nyxbot::OrgRestoreOutcome::Restored(restored)) => {
            if !finish_org_restore_success(&state, &candidate, &claim_id, &restored).await? {
                return Ok(());
            }
            if let Some(bot) = state
                .db
                .collection::<crate::models::channel_bot::ChannelBot>(
                    crate::models::channel_bot::COLLECTION_NAME,
                )
                .find_one(doc! {"_id": &restored.channel_bot_id})
                .await?
            {
                crate::services::channel_bot_health::notify_restored(
                    &state.db,
                    &bot,
                    &candidate.user_id,
                    restored
                        .org_specialist
                        .as_ref()
                        .is_some_and(|b| b.guests.enabled),
                );
            }
            Ok(())
        }
        Err(AppError::SecurityReadinessUnavailable) => {
            defer_org_restore_unavailable(&state.db, &candidate, &claim_id, "readiness_unavailable")
                .await
        }
        Err(error) => {
            if crate::handlers::nyxbot::is_org_access_lost_error(&error) {
                return finish_org_restore_disqualified(
                    &state,
                    &candidate,
                    &claim_id,
                    "live_authority_changed",
                )
                .await;
            }
            if matches!(&error, AppError::Conflict(_))
                && (state
                    .db
                    .collection::<NyxbotChannel>(CHANNELS)
                    .find_one(doc! {
                        "channel_bot_id": &candidate.channel_bot_id,
                        "_id": {"$ne": &candidate.id},
                        "status": {"$in": ["pending", "active"]},
                    })
                    .await?
                    .is_some()
                    || state
                        .db
                        .collection::<Document>(
                            crate::models::channel_conversation::COLLECTION_NAME,
                        )
                        .find_one(doc! {
                            "channel_bot_id": &candidate.channel_bot_id,
                            "is_active": true,
                        })
                        .await?
                        .is_some())
            {
                return finish_org_restore_disqualified(
                    &state,
                    &candidate,
                    &claim_id,
                    "live_binding_or_route",
                )
                .await;
            }
            let reason = crate::handlers::nyxbot::org_restore_error_reason(&error);
            finish_org_restore_failure(&state, &candidate, &claim_id, reason).await
        }
    }
}

pub(crate) async fn list(
    db: &Database,
    after: Option<&str>,
    states: Vec<ReleaseState>,
    limit: i64,
) -> AppResult<Vec<Release>> {
    Ok(db.collection(RELEASES).find(doc! {"_id":{"$gt":after.unwrap_or("")},"native_drain_for":{"$exists":false},"state":{"$in":bson::to_bson(&states).map_err(|_| conflict())?}})
        .sort(doc! {"_id":1}).limit(limit.clamp(1,100)).await?.try_collect().await?)
}

pub(crate) async fn get(db: &Database, id: &str) -> AppResult<Release> {
    db.collection(RELEASES)
        .find_one(doc! {"_id":id})
        .await?
        .ok_or_else(|| AppError::NotFound("Gateway release not found".into()))
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Resolution {
    RetryOriginal,
    PreserveChanged,
    ConfirmMissing,
}

pub(crate) async fn resolve(
    state: &AppState,
    actor: &str,
    id: &str,
    revision: i64,
    inspected: Observation,
    action: Resolution,
    dispatch_drained: bool,
) -> AppResult<()> {
    let release = get(&state.db, id).await?;
    // Older replicas falsely settled all create 400s as not_created. A
    // deliberate admin inspection can recover only positively matching custody;
    // neither missing history nor a generic refusal grants deletion authority.
    let historical_refusal = release.platform == "telegram"
        // not_created ran before retirement on older replicas, so their
        // original reason can still be Setup.
        && matches!(release.reason, ReleaseReason::Setup | ReleaseReason::SetupFailed)
        && release.state == ReleaseState::Settled
        && release.resolution.as_deref() == Some("not_created")
        && release.dispatch_started_at.is_some();
    if release.revision != revision
        || (release.state != ReleaseState::ReviewRequired && !historical_refusal)
        || (historical_refusal && !matches!(&action, Resolution::RetryOriginal))
    {
        return Err(conflict());
    }
    let fresh = observe(state, &release).await?;
    if fresh != inspected || (historical_refusal && !matches!(fresh, Observation::Matching { .. }))
    {
        return Err(conflict());
    }
    let (next, resolution) = match action {
        Resolution::RetryOriginal
            if matches!(fresh, Observation::Matching { .. })
                || (release.gateway_channel_id.is_none()
                    && matches!(fresh, Observation::Missing)) =>
        {
            (ReleaseState::Due, "retry_original")
        }
        Resolution::PreserveChanged
            if !matches!(fresh, Observation::Matching { .. } | Observation::Missing) =>
        {
            (ReleaseState::Settled, "preserved")
        }
        Resolution::ConfirmMissing if fresh == Observation::Missing => {
            if release.gateway_channel_id.is_none()
                && !(dispatch_drained
                    && release
                        .dispatch_started_at
                        .is_some_and(|t| Utc::now() - t >= Duration::hours(UNCERTAIN_HOURS)))
            {
                return Err(AppError::ValidationError(
                    "Uncertain creation requires 24 hours and drained-dispatch attestation".into(),
                ));
            }
            (ReleaseState::Settled, "confirmed_missing")
        }
        _ => {
            return Err(AppError::ValidationError(
                "Resolution does not match the inspected identity".into(),
            ));
        }
    };
    let observation_status = fresh.status();
    let db = state.db.clone();
    let actor = actor.to_owned();
    let id = id.to_owned();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run((db, actor, id, release), |session, (db, actor, id, release)| Box::pin(async move {
        let db = &*db;
        let actor = actor.as_str();
        let id = id.as_str();
        let work:AppResult<_>=Box::pin(async {
            super::platform_bot_config_service::fence_admin(db,actor,session).await?;
            let mut set=doc! {"state":bson::to_bson(&next).map_err(|_| conflict())?,"resolution":resolution,"reviewed_by":actor,
                "claim_id":bson::Bson::Null,"lease_until":bson::Bson::Null,"next_attempt_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()};
            if next==ReleaseState::Settled {set.insert("settled_at",bson::DateTime::now());}
            if next==ReleaseState::Due && release.due_at.is_none() {set.insert("due_at",bson::DateTime::now());}
            let mut update=doc! {"$set":set,"$inc":{"revision":1_i64}};
            if next==ReleaseState::Due {update.insert("$unset",doc! {"settled_at":""});}
            if db.collection::<Release>(RELEASES).update_one(doc! {"_id":id,"state":bson::to_bson(&release.state).map_err(|_|conflict())?,"revision":revision},update)
                .session(&mut *session).await?.matched_count!=1 {return Err(conflict());}
            audit(db,session,actor,"nyxbot_gateway_release_reviewed",json!({"obligation_id":id,"channel_id":release.channel_id,"resolution":resolution,"observation_status":observation_status})).await?;
            if next==ReleaseState::Settled {audit(db,session,actor,"nyxbot_gateway_release_settled",json!({"obligation_id":id,"resolution":resolution,"observation_status":observation_status})).await?;}
            Ok(())
        }).await;transactions::transaction_result(work)
    })).await.map_err(transactions::map_transaction_error)
}

pub(crate) async fn continue_setup(state: &AppState, release: &Release) -> AppResult<()> {
    if state
        .db
        .collection::<Release>(RELEASES)
        .find_one(setup_fence(release))
        .await?
        .is_none()
        || !destination(state, release).await?
    {
        return Err(conflict());
    }
    Ok(())
}

#[cfg(test)]
mod org_restore_tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn org_restore_cutover_is_strict() {
        let cutover = Utc.timestamp_millis_opt(ORG_RESTORE_CUTOVER).unwrap();
        assert!(org_restore_event_qualifies(cutover - Duration::seconds(1)));
        assert!(!org_restore_event_qualifies(cutover));
        assert!(!org_restore_event_qualifies(cutover + Duration::seconds(1)));
    }

    #[test]
    fn org_restore_retry_schedule_is_bounded() {
        assert_eq!(org_restore_retry_delay(1), Duration::minutes(1));
        assert_eq!(org_restore_retry_delay(2), Duration::minutes(5));
        assert_eq!(org_restore_retry_delay(3), Duration::minutes(15));
        assert_eq!(org_restore_retry_delay(4), Duration::hours(1));
        assert_eq!(org_restore_retry_delay(5), Duration::hours(6));
        assert_eq!(org_restore_retry_delay(99), Duration::hours(6));
    }
}

#[cfg(test)]
#[tokio::test]
async fn release_sweep_checks_for_due_work_before_claiming() {
    use crate::services::job_health::mongo::page_tests::{add, budget, database, id};
    let db = database("release_pages").await;
    let state = crate::test_utils::test_app_state(db.clone());
    let now = bson::DateTime::now();
    let later = bson::DateTime::from_millis(now.timestamp_millis() + 3_600_000);
    budget(DbJob::GatewayRelease, Box::pin(sweep(&state)), 14)
        .await
        .unwrap();
    for (from, to) in [(0, 0), (0, 1), (1, 10), (10, 100), (100, 300)] {
        add(&db,RELEASES,(from..to).map(|i|doc!{
            "_id":id(i),"schema_version":1,"owner_user_id":id(i),"channel_id":id(i),"channel_bot_id":id(i),"bot_owner_id":id(i),
            "platform":"slack","gateway_service_id":id(i),"gateway_base_url":"https://example.invalid","creator_issuer":"test",
            "binding_id":id(i),"agent_api_key_id":id(i),"route_api_key_id":id(i),"state":"due","reason":"disconnect",
            "next_attempt_at":later,"attempt_count":0_i64,"revision":1_i64,"created_at":now,"updated_at":now
        })).await;
        budget(DbJob::GatewayRelease, Box::pin(sweep(&state)), 9)
            .await
            .unwrap();
    }
    db.collection::<Document>(RELEASES)
        .update_one(doc! {"_id":id(299)}, doc! {"$set":{"next_attempt_at":now}})
        .await
        .unwrap();
    assert_eq!(release_attempts(&db, 7).await, 7);
    assert_eq!(claim(&db, None).await.unwrap().unwrap().id, id(299));
    assert_eq!(release_attempts(&db, 7).await, 0);
    db.drop().await.unwrap();
}

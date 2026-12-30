//! Metadata-only engine attempts, capacity waiting and durable settlement diagnostics.
use chrono::{DateTime, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde_json::json;

use super::{
    assistant_nyxagent::{TurnError, WorkerFence},
    audit_service::{self, AuditActor},
};
use crate::{
    errors::AppResult,
    models::{
        assistant_conversation::{ActiveTurn, AssistantConversation, COLLECTION_NAME},
        assistant_message::TurnMetadata,
    },
};

use super::assistant_engine_policy as policy;
pub use super::assistant_engine_policy::CAPACITY_ACKNOWLEDGEMENT;

pub fn origin(turn: &ActiveTurn) -> &'static str {
    super::job_health::capacity::Origin::from(turn.origin).label()
}

pub fn metadata(turn: &ActiveTurn, now: DateTime<Utc>) -> TurnMetadata {
    let active_wait_ms = turn
        .capacity_wait_started_at
        .filter(|_| turn.waiting_for_capacity)
        .map_or(0, |started| {
            (now - started).num_milliseconds().max(0) as u64
        });
    let mut timing = turn.timing.clone();
    timing.total_ms = (now - turn.started_at).num_milliseconds().max(0) as u64;
    timing.admission_wait_ms = turn
        .capacity_accepted_at
        .zip(turn.engine_request_started_at)
        .map_or(0, |(accepted, started)| {
            (accepted - started).num_milliseconds().max(0) as u64
        });
    TurnMetadata {
        group_source_id: None,
        workspace_ask: None,
        workspace_labels: vec![],
        connect_links: turn.connect_links.clone(),
        desktop_handoff_turn_id: None,
        channel_credit_notice: None,
        machine_handoff: None,
        model_policy_reason: None,
        model_policy_notice: None,
        eligibility_revision: 0,
        channel_bot_notices: Vec::new(),
        channel_text_completeness: Default::default(),
        continued_after_restart: turn
            .restart_admission
            .as_ref()
            .is_some_and(|source| source.continued_after_restart),
        voice_link_publication: None,
        links_in_chat: None,
        artifact_recovery_target: None,
        artifact_delivery: None,
        work: None,
        timing: Some(timing),
        failure_reason: None,
        channel_delivery: None,
        attempts: Some(turn.engine_attempts),
        capacity_wait_ms: Some(turn.capacity_wait_ms.saturating_add(active_wait_ms)),
    }
}

pub(super) fn channel_retry_guard(
    row: &AssistantConversation,
    session: Option<&str>,
) -> bson::Document {
    doc! {
        "active_turn.worker_instance.id": &super::assistant_engine_worker::instance().id,
        "active_turn.capacity_accepted_at": bson::Bson::Null,
        "active_turn.model_attempt_id": bson::Bson::Null,
        "active_turn.activity_total": {"$in":[0,bson::Bson::Null]},
        "active_turn.reply.text": {"$in":["",bson::Bson::Null]},
        "nyxagent_session_id": session,
        "credential_api_key_id": &row.credential_api_key_id,
    }
}

pub async fn attempt(
    db: &Database,
    row: &AssistantConversation,
    request_key: &str,
    capacity_deadline: DateTime<Utc>,
    input: Option<super::assistant_nyxagent_runtime::window_record::SealedInput>,
    channel_retry_session: Option<&Option<String>>,
    expected_window: Option<&str>,
) -> AppResult<u32> {
    let mut update = doc! {"$inc": {"active_turn.engine_attempts": 1}};
    let mut filter =
        WorkerFence::matching(row, doc! {"active_turn.stop_requested": {"$ne": true}})?;
    if let Some(session) = channel_retry_session {
        filter.extend(channel_retry_guard(row, session.as_deref()));
    }
    let mut enrolled = false;
    if let Some(turn) = &row.active_turn
        && let Some(admission) = &turn.restart_admission
        && let Some(deployment) = &admission.reattach
    {
        let window = crate::models::assistant_conversation::ReattachWindow {
            retained_authority: super::execution_permission_dispatch::proposals::window_identity(
                row,
                turn,
                request_key,
            )?,
            channel_capacity_retry: channel_retry_session.is_some(),
            refusal: None,
            accepted: false,
            next_continuation: None,
            input_context_version: input.as_ref().and_then(|s| s.version),
            input: input.map(|s| s.ciphertext),
            key: request_key.to_owned(),
            terminal: false,
            capacity_deadline,
            absence_retry_before: super::assistant_turn_restart::absence_retry_before(
                turn.started_at,
                Utc::now(),
                deployment.limits.absence_retention_seconds,
            ),
        };
        filter.insert("credential_api_key_id", &admission.credential_id);
        filter.insert(
            "$or",
            vec![
                doc! {"active_turn.restart_admission.window": bson::Bson::Null},
                doc! {"active_turn.restart_admission.window.key": request_key,
                "active_turn.restart_admission.window.accepted": {"$ne":true},
                "active_turn.restart_admission.window.terminal": {"$ne":true}},
                doc! {"active_turn.restart_admission.window.key": {"$ne":request_key},
                "active_turn.restart_admission.window.terminal": true},
            ],
        );
        filter.insert(
            "active_turn.restart_admission.credential_ended",
            doc! {"$ne":true},
        );
        update.insert("$set", doc! {"active_turn.restart_admission.window": bson::to_bson(&window)
            .map_err(|_| crate::errors::AppError::Internal("Cannot encode assistant request window".into()))?});
        enrolled = true;
    }
    let retained = super::execution_permission_dispatch::proposals::retained_turn(row);
    let saved = if retained || enrolled {
        if let Some(key) = expected_window {
            filter.insert("active_turn.restart_admission.window.key", key);
        } else if retained {
            filter.insert("active_turn.restart_admission.window", bson::Bson::Null);
        }
        let context = (
            db,
            row,
            &filter,
            &update,
            expected_window,
            enrolled,
            request_key,
            retained,
        );
        super::transaction_service::run_db_only(
            db,
            &context,
            |session, (db, row, filter, update, expected_window, enrolled, request_key, retained)| {
                Box::pin(async move {
                    let current = if *retained { super::assistant_turn_restart::fence_recovery_in_session(
                        db,
                        session,
                        row,
                        *expected_window,
                    )
                    .await? } else {
                        db.collection::<AssistantConversation>(COLLECTION_NAME).find_one((*filter).clone())
                            .session(&mut *session).await?.ok_or(crate::errors::AppError::AssistantTurnRequired)?
                    };
                    let mut update = (*update).clone();
                    if *enrolled
                        && current
                            .active_turn
                            .as_ref()
                            .is_some_and(|turn| turn.reply.is_some())
                    {
                        update
                            .get_document_mut("$set")
                            .map_err(|_| crate::errors::AppError::AssistantTurnRequired)?
                            .insert("active_turn.reply.window_key", *request_key);
                        update.insert("$unset", doc! {"active_turn.reply.upstream": ""});
                    }
                    if *enrolled && let Some(source) = row.active_turn.as_ref().and_then(|turn|turn.restart_admission.as_ref()) {
                        db.collection::<bson::Document>(super::assistant_service_execution::COLLECTION)
                            .update_one(doc! {"_id":&source.reply_id,"kind":"model_attempt","active":true},doc! {"$set":{"window_key":*request_key}})
                            .session(&mut *session).await?;
                    }
                    db.collection::<bson::Document>(COLLECTION_NAME)
                        .find_one_and_update((*filter).clone(), update)
                        .return_document(mongodb::options::ReturnDocument::After)
                        .projection(doc! {"active_turn.engine_attempts": 1})
                        .session(session)
                        .await?
                        .ok_or_else(|| {
                            crate::errors::AppError::Conflict("Assistant turn ended".into())
                        })
                })
            },
        )
        .await?
    } else {
        let collection = db.collection::<bson::Document>(COLLECTION_NAME);
        let mut command = collection
            .find_one_and_update(filter, update)
            .return_document(mongodb::options::ReturnDocument::After)
            .projection(doc! {"active_turn.engine_attempts": 1});
        if enrolled {
            command = command.write_concern(mongodb::options::WriteConcern::majority());
        }
        command
            .await?
            .ok_or_else(|| crate::errors::AppError::Conflict("Assistant turn ended".into()))?
    };
    Ok(saved
        .get_document("active_turn")
        .ok()
        .and_then(|turn| {
            turn.get_i64("engine_attempts")
                .ok()
                .or_else(|| turn.get_i32("engine_attempts").ok().map(i64::from))
        })
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1))
}

pub fn accepted<'a>(
    db: &'a Database,
    row: &'a AssistantConversation,
    window_key: Option<&'a str>,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    Box::pin(async move {
        let turn_id = row
            .active_turn
            .as_ref()
            .expect("claimed turn")
            .turn_id
            .clone();
        let accepted_at = bson::DateTime::now();
        // The common acceptance path needs no audit or transaction. Read the
        // persisted wait flag: the executor's conversation snapshot is stale.
        let mut accepted = doc! {"$set": {
            "active_turn.waiting_for_capacity": false,
            "active_turn.capacity_accepted_at": {"$ifNull": ["$active_turn.capacity_accepted_at", accepted_at]},
            "active_turn.capacity_wait_note_origin": bson::Bson::Null,
        }};
        if window_key.is_some() {
            accepted
                .get_document_mut("$set")
                .expect("acceptance fields")
                .insert("active_turn.restart_admission.window.accepted", true);
        }
        if super::execution_permission_dispatch::proposals::retained_turn(row) {
            let context = (db, row, window_key, &accepted);
            return super::transaction_service::run_db_only(
                db,
                &context,
                |session, (db, row, key, accepted)| {
                    Box::pin(async move {
                        let current = super::assistant_turn_restart::fence_recovery_in_session(
                            db, session, row, *key,
                        ).await?;
                        let completed_wait = current.active_turn.as_ref()
                            .filter(|turn| turn.waiting_for_capacity)
                            .and_then(|turn| turn.capacity_wait_started_at)
                            .is_some_and(|started| accepted_at.timestamp_millis() > started.timestamp_millis());
                        let mut filter = WorkerFence::matching(
                            row, doc! {"active_turn.stop_requested": false},
                        )?;
                        match key {
                            Some(key) => {
                                filter.insert("active_turn.restart_admission.window.key", *key);
                                filter.insert("active_turn.restart_admission.window.terminal", doc! {"$ne": true});
                            }
                            None => {
                                filter.insert("active_turn.restart_admission.window", bson::Bson::Null);
                            }
                        }
                        let wait = doc! {"$set": {"active_turn.capacity_wait_ms": {"$add": [
                            {"$ifNull": ["$active_turn.capacity_wait_ms", 0]},
                            {"$cond": [{"$and": [
                                {"$eq": ["$active_turn.waiting_for_capacity", true]},
                                {"$ne": [{"$ifNull": ["$active_turn.capacity_wait_started_at", null]}, null]},
                            ]}, {"$max": [0, {"$subtract": [accepted_at, "$active_turn.capacity_wait_started_at"]}]}, 0]},
                        ]}}};
                        let saved = db.collection::<AssistantConversation>(COLLECTION_NAME)
                            .find_one_and_update(filter, vec![wait, (*accepted).clone()])
                            .return_document(mongodb::options::ReturnDocument::After)
                            .session(&mut *session)
                            .await?
                            .ok_or(crate::errors::AppError::AssistantTurnRequired)?;
                        let turn = saved.active_turn.as_ref()
                            .ok_or(crate::errors::AppError::AssistantTurnRequired)?;
                        let data = metadata(turn, Utc::now());
                        if completed_wait && data.capacity_wait_ms.is_some_and(|ms| ms > 0) {
                            audit_service::log_actor_event_in_transaction(
                                db, session, &actor(&row.user_id), "assistant_turn_capacity_wait",
                                json!({
                                    "conversation_id": row.id, "turn_id": turn.turn_id,
                                    "waited_ms": data.capacity_wait_ms, "attempts": data.attempts,
                                    "origin": origin(turn),
                                }),
                            ).await?;
                        }
                        Ok(())
                    })
                },
            ).await;
        }
        if db
            .collection::<bson::Document>(COLLECTION_NAME)
            .update_one(
                WorkerFence::matching(
                    row,
                    doc! {"$or": [{"active_turn.capacity_wait_started_at": bson::Bson::Null},
                    {"active_turn.waiting_for_capacity": {"$ne": true}}]},
                )?,
                vec![accepted.clone()],
            )
            .await?
            .matched_count
            == 1
        {
            return Ok(());
        }
        let db = db.clone();
        let row = row.clone();
        let mut session = db.client().start_session().await?;
        session.start_transaction().and_run2(async move |session| {
        let result: AppResult<()> = async {
            let Some(saved) = db.collection::<AssistantConversation>(COLLECTION_NAME)
                .find_one_and_update(
                    WorkerFence::matching(&row, doc! {"active_turn.waiting_for_capacity": true, "active_turn.capacity_wait_started_at": {"$ne": bson::Bson::Null}})?,
                    vec![doc! {"$set": {"active_turn.capacity_wait_ms": {"$add": [
                        {"$ifNull": ["$active_turn.capacity_wait_ms", 0]},
                        {"$max": [0, {"$subtract": [accepted_at, "$active_turn.capacity_wait_started_at"]}]},
                    ]}}}, accepted.clone()],
                ).return_document(mongodb::options::ReturnDocument::After).session(&mut *session).await?
            else { return Ok(()); };
            let turn = saved.active_turn.as_ref().expect("matched turn");
            let data = metadata(turn, Utc::now());
            if data.capacity_wait_ms.is_some_and(|ms| ms > 0) {
                audit_service::log_actor_event_in_transaction(&db, session, &actor(&row.user_id), "assistant_turn_capacity_wait", json!({
                    "conversation_id": row.id, "turn_id": turn_id, "waited_ms": data.capacity_wait_ms,
                    "attempts": data.attempts, "origin": origin(turn),
                })).await?;
            }
            Ok(())
        }.await;
        super::api_key_mutation_service::transaction_result(result)
    }).await.map_err(super::api_key_mutation_service::map_transaction_error)
    })
}

pub async fn failed_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &AssistantConversation,
    turn: &ActiveTurn,
    error: &TurnError,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let data = metadata(turn, now);
    audit_service::log_actor_event_in_transaction(db, session, &actor(&row.user_id), "assistant_turn_failed", json!({
        "conversation_id": row.id, "turn_id": turn.turn_id, "channel_event_id":turn.channel_event_id,
        "timing":data.timing,"code": error.code, "stage": error.stage,
        "upstream_code": error.upstream_code, "http_status": error.http_status, "origin": origin(turn),
        "failure_reason": error.metadata.as_ref().and_then(|data| data.failure_reason.as_ref()),
        "attempts": data.attempts, "capacity_wait_ms": data.capacity_wait_ms, "trigger_run_id": turn.trigger_run_id,
        "worker_instance": turn.worker_instance, "settled_by_worker_instance": super::assistant_engine_worker::instance(),
        "heartbeat_age_ms": heartbeat_age(turn, Some(error), now),
    })).await
}

pub async fn run_metadata_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &AssistantConversation,
    turn: &ActiveTurn,
    data: &TurnMetadata,
) -> AppResult<()> {
    if let Some(run_id) = turn.trigger_run_id.as_ref() {
        let reason = doc! {"$literal": bson::to_bson(&data.failure_reason)
        .map_err(|e| crate::errors::AppError::Internal(e.to_string()))?};
        db.collection::<bson::Document>(crate::models::trigger_run::COLLECTION_NAME)
            .update_one(
                doc! {"_id": run_id, "user_id": &row.user_id, "turn_id": &turn.turn_id},
                vec![doc! {"$set": {
                    "work": {
                        "owner_id": {"$literal":row.agent_owner_id.as_deref().unwrap_or(&row.user_id)},
                        "trigger_run_id": {"$literal":run_id},
                        "source": {"$cond":[{"$ne":[{"$ifNull":["$confirmation_policy",null]},null]},"event","scheduled"]},
                        "business_system_success": {"$or":[{"$ifNull":["$work.business_system_success",false]},turn.business_system_success]},
                    },
                    "attempts": {"$add": [{"$ifNull": ["$attempts", 0]}, i64::from(turn.engine_attempts)]},
                    "capacity_wait_ms": {"$add": [{"$ifNull": ["$capacity_wait_ms", 0]}, data.capacity_wait_ms.unwrap_or(0) as i64]},
                    // A terminal coordinator decision can precede settlement of its last turn.
                    "failure_reason": {"$cond": [{"$eq": ["$outcome", "failed"]},
                        {"$cond": [{"$eq": ["$reason", "cancelled"]}, null, {"$ifNull": ["$failure_reason", &reason]}]}, &reason]},
                }}],
            )
            .session(session)
            .await?;
    }
    Ok(())
}

fn actor(user_id: &str) -> AuditActor {
    AuditActor {
        user_id: user_id.into(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    }
}

pub fn settled(
    row: &AssistantConversation,
    turn: &ActiveTurn,
    error: Option<&TurnError>,
    now: DateTime<Utc>,
) {
    crate::turn_trace::milestone(
        &turn.turn_id,
        crate::turn_trace::Stage::Execution,
        Some((now - turn.started_at).num_milliseconds().max(0) as u64),
        Some(match error {
            Some(error) if error.code == "cancelled" => crate::turn_trace::Outcome::Cancelled,
            Some(_) => crate::turn_trace::Outcome::Failed,
            None => crate::turn_trace::Outcome::Completed,
        }),
    );
    let data = metadata(turn, now);
    if let Some(wait) = data.capacity_wait_ms.filter(|wait| *wait > 0) {
        crate::turn_trace::milestone(
            &turn.turn_id,
            crate::turn_trace::Stage::CapacityWait,
            Some(wait),
            None,
        );
    }
    let worker = super::assistant_engine_worker::instance();
    let failure = error
        .and_then(|error| error.metadata.as_ref())
        .and_then(|data| data.failure_reason.as_ref());
    tracing::info!(target: "nyxid::assistant_engine", conversation_id = %row.id, turn_id = %turn.turn_id,
        worker_instance = %worker.id, worker_hostname = worker.hostname.as_deref(),
        turn_worker_instance = turn.worker_instance.as_ref().map(|worker| worker.id.as_str()),
        turn_worker_hostname = turn.worker_instance.as_ref().and_then(|worker| worker.hostname.as_deref()),
        heartbeat_age_ms = heartbeat_age(turn, error, now),
        code = error.map_or("completed", |e| e.code), stage = error.map(|e| e.stage.as_str()),
        upstream_code = error.and_then(|e| e.upstream_code.as_deref()), http_status = error.and_then(|e| e.http_status),
        failure_source = failure.map(|reason| reason.source.as_str()),
        failure_stage = failure.map(|reason| reason.stage.as_str()),
        failure_code = failure.map(|reason| reason.code.as_str()),
        failure_http_status = failure.and_then(|reason| reason.http_status),
        failure_nyxid_error_code = failure.and_then(|reason| reason.nyxid_error_code),
        attempts = error.and_then(TurnError::attempts).or(data.attempts),
        capacity_wait_ms = error.and_then(TurnError::capacity_wait_ms).or(data.capacity_wait_ms).unwrap_or(0),
        duration_ms = (now - turn.started_at).num_milliseconds().max(0), origin = origin(turn),
        trigger_run_id = turn.trigger_run_id.as_deref(), restart_eligibility = turn.restart_eligibility.as_deref(), "Assistant turn settled");
}

fn heartbeat_age(turn: &ActiveTurn, error: Option<&TurnError>, now: DateTime<Utc>) -> Option<i64> {
    error?;
    turn.heartbeat_at
        .map(|at| (now - at).num_milliseconds().max(0))
}

pub async fn request_started(
    db: &Database,
    row: &AssistantConversation,
    started: DateTime<Utc>,
    deadline: DateTime<Utc>,
) -> AppResult<()> {
    db.collection::<bson::Document>(COLLECTION_NAME).update_one(
        WorkerFence::matching(row, doc! {"active_turn.stop_requested": {"$ne": true}})?,
        vec![
            doc! {"$set": {
                "active_turn.engine_request_started_at": {"$ifNull": ["$active_turn.engine_request_started_at", bson::DateTime::from_chrono(started)]},
                "active_turn.capacity_wait_deadline": {"$ifNull": ["$active_turn.capacity_wait_deadline", bson::DateTime::from_chrono(deadline)]},
            }},
            // A turn that queued has left the queue by now, even if its own
            // best-effort display update was lost.
            doc! {"$unset": ["active_turn.queued_at", "active_turn.queue_deadline"]},
        ],
    ).await?;
    Ok(())
}

pub async fn acknowledge(
    db: &Database,
    row: &AssistantConversation,
    now: DateTime<Utc>,
) -> AppResult<Option<ActiveTurn>> {
    Ok(db.collection::<AssistantConversation>(COLLECTION_NAME).find_one_and_update(
        WorkerFence::matching(row, doc! {"active_turn.origin": {"$ne": "trigger"}, "active_turn.trigger_run_id": bson::Bson::Null,
            "active_turn.capacity_accepted_at": bson::Bson::Null, "active_turn.stop_requested": {"$ne": true},
            "active_turn.engine_request_started_at": {"$lte": bson::DateTime::from_chrono(now - chrono::Duration::from_std(policy::ACK_DELAY).expect("bounded acknowledgement delay"))},
            "active_turn.capacity_wait_deadline": {"$gt": bson::DateTime::from_chrono(now)},
        })?,
        doc! {"$set": {"active_turn.capacity_wait_note_origin": "nyxid_system"}},
    ).return_document(mongodb::options::ReturnDocument::After).await?.and_then(|row| row.active_turn))
}

pub async fn claim_notice(
    db: &Database,
    row: &AssistantConversation,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    Ok(db.collection::<AssistantConversation>(COLLECTION_NAME).update_one(
        WorkerFence::matching(row, doc! {"active_turn.capacity_wait_note_origin": "nyxid_system", "active_turn.stop_requested": {"$ne": true},
            "active_turn.capacity_accepted_at": bson::Bson::Null,
            "active_turn.origin": {"$ne": "trigger"}, "active_turn.trigger_run_id": bson::Bson::Null,
            "active_turn.engine_request_started_at": {"$lte": bson::DateTime::from_chrono(now - chrono::Duration::from_std(policy::ACK_DELAY).expect("bounded acknowledgement delay"))},
            "active_turn.capacity_notice_claimed": {"$ne": true},
            "active_turn.checking_notice_claimed": {"$ne": true}})?,
        doc! {"$set": {"active_turn.capacity_notice_claimed": true}},
    ).await?.modified_count == 1)
}

/// Human-readable elapsed time, rounded up to a whole second on every surface.
pub fn wait_duration(wait_ms: u64) -> String {
    let seconds = wait_ms.div_ceil(1_000);
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    let mut parts = Vec::with_capacity(2);
    if minutes > 0 {
        parts.push(format!(
            "{minutes} minute{}",
            if minutes == 1 { "" } else { "s" }
        ));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!(
            "{seconds} second{}",
            if seconds == 1 { "" } else { "s" }
        ));
    }
    parts.join(" ")
}

pub fn capacity_message(wait_ms: Option<u64>) -> String {
    let waited = wait_ms
        .filter(|ms| *ms > 0)
        .map_or_else(String::new, |ms| format!(" (waited {})", wait_duration(ms)));
    format!("NyxBot is at capacity right now{waited}. Try again shortly.")
}

/// One write on the first semantic model output, never on every SSE chunk.
pub(crate) async fn first_output_owned(
    db: &Database,
    row: &AssistantConversation,
    window_key: Option<&str>,
) -> AppResult<()> {
    if !super::execution_permission_dispatch::proposals::retained_turn(row) {
        return first_output(db, row).await;
    }
    let turn = row
        .active_turn
        .as_ref()
        .ok_or(crate::errors::AppError::AssistantTurnRequired)?;
    let elapsed = (Utc::now() - turn.started_at).num_milliseconds().max(0);
    let context = (db, row, window_key, elapsed);
    let changed = super::transaction_service::run_db_only(
        db,
        &context,
        |session, (db, row, key, elapsed)| {
            Box::pin(async move {
                super::assistant_turn_restart::fence_recovery_in_session(db, session, row, *key)
                    .await?;
                Ok(db
                    .collection::<bson::Document>(COLLECTION_NAME)
                    .update_one(
                        WorkerFence::matching(
                            row,
                            doc! {"active_turn.timing.first_output_ms": null},
                        )?,
                        doc! {"$set": {"active_turn.timing.first_output_ms": *elapsed}},
                    )
                    .session(session)
                    .await?
                    .modified_count
                    == 1)
            })
        },
    )
    .await?;
    if changed {
        crate::turn_trace::milestone(
            &turn.turn_id,
            crate::turn_trace::Stage::FirstOutput,
            Some(elapsed as u64),
            None,
        );
    }
    Ok(())
}

pub async fn first_output(db: &Database, row: &AssistantConversation) -> AppResult<()> {
    let turn = row.active_turn.as_ref().expect("claimed turn");
    let elapsed = (Utc::now() - turn.started_at).num_milliseconds().max(0);
    let saved = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .update_one(
            WorkerFence::matching(
                row,
                doc! {"active_turn.timing.first_output_ms":bson::Bson::Null},
            )?,
            doc! {"$set":{"active_turn.timing.first_output_ms":elapsed}},
        )
        .await?;
    if saved.modified_count == 1 {
        crate::turn_trace::milestone(
            &turn.turn_id,
            crate::turn_trace::Stage::FirstOutput,
            Some(elapsed as u64),
            None,
        );
    }
    Ok(())
}

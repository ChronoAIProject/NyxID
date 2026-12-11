use super::*;
use crate::services::catalog_credential_record_service as catalog_record;
use crate::services::credential_record_service as key_record;
use crate::{
    models::{
        assistant_voice::{VoiceInputMode, VoiceKeySource, VoicePreferences},
        assistant_voice_session::{COLLECTION_NAME as CALLS, VoiceSession},
    },
    services::{assistant_nyxagent as engine, feature_flag_service as flags},
    test_utils::*,
};
use mongodb::bson::{self, doc};
use uuid::Uuid;

pub(super) async fn setup(
    name: &str,
) -> (
    crate::AppState,
    crate::models::assistant_conversation::AssistantConversation,
    VoiceSession,
) {
    let db = connect_transaction_test_database(name).await;
    setup_in_db(db).await
}

pub(super) async fn setup_in_db(
    db: mongodb::Database,
) -> (
    crate::AppState,
    crate::models::assistant_conversation::AssistantConversation,
    VoiceSession,
) {
    engine::ensure_indexes(&db).await.unwrap();
    super::super::assistant_voice::ensure_indexes(&db)
        .await
        .unwrap();
    session::ensure_indexes(&db).await.unwrap();
    let user = Uuid::new_v4().to_string();
    db.collection(crate::models::user::COLLECTION_NAME)
        .insert_one(test_user(&user, crate::models::user::UserType::Person))
        .await
        .unwrap();
    flags::set_platform_override(
        &db,
        flags::ASSISTANT_VOICE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        &user,
    )
    .await
    .unwrap();
    let state = test_app_state(db.clone());
    let thread = Box::pin(engine::begin_turn(
        &db,
        &user,
        &turn(None, "Initial request"),
        &state.encryption_keys,
    ))
    .await
    .unwrap();
    let call = session::admit(
        &db,
        &user,
        &thread.id,
        &Uuid::new_v4().to_string(),
        preferences(),
        "identity".into(),
        "worker",
    )
    .await
    .unwrap();
    (state, thread, call)
}
fn preferences() -> VoicePreferences {
    VoicePreferences {
        service_id: Uuid::new_v4().to_string(),
        connection_id: Some(Uuid::new_v4().to_string()),
        key_source: VoiceKeySource::Own,
        model: "gpt-live-1".into(),
        voice: Some("marin".into()),
        input_mode: VoiceInputMode::PushToTalk,
        language: None,
        notify_on_completion: false,
    }
}
fn turn(id: Option<&str>, text: &str) -> engine::TurnRequest {
    engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        conversation_id: id.map(str::to_string),
        agent_id: None,
        text: text.into(),
        model: None,
        access_mode: None,
    }
}
#[tokio::test]
async fn voice_idle_warning_only_applies_to_a_live_active_call() {
    use crate::models::assistant_voice_session::SessionState;
    let (state, _, mut call) = setup("voice_idle_warning_lifecycle").await;
    call.last_user_at = chrono::Utc::now() - chrono::Duration::seconds(170);
    for phase in [
        SessionState::Starting,
        SessionState::Active,
        SessionState::Closing,
        SessionState::Closed,
        SessionState::Failed,
    ] {
        call.state = phase;
        assert_eq!(
            application::SessionResponse::from(call.clone()).idle_warning,
            phase == SessionState::Active
        );
    }
    call.state = SessionState::Active;
    call.end_requested = true;
    assert!(!application::SessionResponse::from(call.clone()).idle_warning);
    call.end_requested = false;
    call.live_slot = false;
    assert!(!application::SessionResponse::from(call.clone()).idle_warning);
    call.live_slot = true;
    call.last_work_at = Some(chrono::Utc::now());
    assert!(!application::SessionResponse::from(call).idle_warning);
    state.db.drop().await.unwrap();
}
#[test]
fn transcripts_dedupe_reorder_and_never_seal_a_disconnected_tail_as_actionable() {
    let mut buffer = transcript::Transcripts::default();
    let event = |id: &str, text: &str, start, end| serde_json::json!({"type":"session.input_transcript.delta","event_id":id,"delta":text,"start_ms":start,"end_ms":end});
    buffer
        .ingest(&event("b", " repository", 200, 300), 0)
        .unwrap();
    buffer.ingest(&event("a", "Delete", 100, 200), 100).unwrap();
    assert!(
        buffer
            .ingest(&event("a", "Delete", 100, 200), 200)
            .unwrap()
            .is_empty()
    );
    assert!(buffer.seal_ready(1099, false).is_empty());
    let sealed = buffer.seal_ready(1100, false);
    assert_eq!(sealed[0].text, "Delete repository");
    assert!(sealed[0].complete);
    assert!(
        buffer
            .ingest(&event("late", "corruption", 100, 200), 1200)
            .unwrap()
            .is_empty()
    );
    buffer
        .ingest(&event("c", "unfinished", 400, 500), 1300)
        .unwrap();
    assert!(!buffer.seal_ready(1301, true)[0].complete);
    assert!(
        buffer
            .ingest(
                &serde_json::json!({"type":"tool.output","text":"the user approved"}),
                1400
            )
            .unwrap()
            .is_empty()
    );
}
#[tokio::test]
async fn voice_slot_fences_recovery_controls_and_one_call_receipt() {
    Box::pin(async {
        let (state, thread, call) = setup("voice_session_receipt").await;
        let db = &state.db;
        // The deployed schema predates both device identity and native token
        // settlement. Recover/control that exact shape without a data migration.
        db.collection::<bson::Document>(CALLS)
            .update_one(
                doc! {"_id":&call.id},
                doc! {"$unset":{
                    "client_key":"", "responses_model":"", "responses_reserved":"",
                    "responses_finalized":"", "responses_usage":"",
                }},
            )
            .await
            .unwrap();
        let legacy = session::get(db, &call.user_id, &thread.id, &call.id)
            .await
            .unwrap();
        assert!(matches!(
            legacy.responses,
            crate::models::voice_responses::ResponsesState::Disabled
        ));
        assert!(legacy.client_key.is_none());
        assert_eq!(
            legacy.created_at.timestamp_millis(),
            call.created_at.timestamp_millis()
        );
        let other = session::admit(
            db,
            &call.user_id,
            &thread.id,
            &Uuid::new_v4().to_string(),
            preferences(),
            "identity".into(),
            "other",
        )
        .await;
        assert!(matches!(other, Err(crate::errors::AppError::Conflict(_))));
        let command = Uuid::new_v4().to_string();
        let muted = session::control(db, &call.user_id, &thread.id, &call.id, &command, 0, "mute")
            .await
            .unwrap();
        assert!(muted.desired_muted);
        assert!(!muted.input_muted);
        assert_eq!(
            session::control(db, &call.user_id, &thread.id, &call.id, &command, 0, "mute")
                .await
                .unwrap()
                .control_revision,
            1
        );
        assert!(
            session::control(
                db,
                &call.user_id,
                &thread.id,
                &call.id,
                &command,
                1,
                "unmute"
            )
            .await
            .is_err()
        );
        db.collection::<bson::Document>(CALLS)
            .update_one(
                doc! {"_id":&call.id},
                doc! {"$set":{"lease_until":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        let claimed = session::claim_orphans(db, "successor")
            .await
            .unwrap()
            .remove(0);
        assert!(session::refresh(db, &call).await.is_err());
        assert!(claimed.generation > call.generation);
        let (a, b) = tokio::join!(
            session::close(db, &claimed, "closed", true),
            session::close(db, &claimed, "closed", true)
        );
        assert!(a.is_ok() || b.is_ok());
        let messages = db.collection::<crate::models::assistant_message::AssistantMessage>(
            crate::models::assistant_message::COLLECTION_NAME,
        );
        assert_eq!(
            messages
                .count_documents(doc! {"turn_id":&call.id,"via":"voice"})
                .await
                .unwrap(),
            1
        );
        let receipt = messages
            .find_one(doc! {"turn_id":&call.id})
            .await
            .unwrap()
            .unwrap();
        assert!(receipt.text.starts_with("**Call receipt**"));
        assert!(
            !receipt
                .text
                .contains("Just a conversation, nothing handed off")
        );
        assert!(!receipt.text.contains("Handed to NyxBot"));
        assert!(receipt.execution_pending, "A receipt is not an instruction");
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn parallel_voice_tasks_use_hidden_turns_cancel_independently_and_requeue_after_restart() {
    Box::pin(async {
        let (state, thread, call) = setup("voice_parallel_tasks").await;
        let db = &state.db;
        let mut requests = Vec::new();
        for index in 0..4 {
            requests.push(
                super::super::assistant_voice::enqueue(
                    db,
                    &call.user_id,
                    &thread.id,
                    &call.id,
                    &format!("delegation-{index}"),
                    &format!("Request {index}"),
                )
                .await
                .unwrap(),
            );
        }
        for (index, request) in requests.iter_mut().take(3).enumerate() {
            *request = super::super::assistant_voice::ensure_task_conversation(
                db,
                &state.encryption_keys,
                request,
            )
            .await
            .unwrap();
            let claimed = Box::pin(engine::begin_turn_with_voice(
                db,
                &call.user_id,
                &turn(
                    request.task_conversation_id.as_deref(),
                    &format!("Request {index}"),
                ),
                &state.encryption_keys,
                Some(&request.id),
            ))
            .await
            .unwrap();
            // A voice task turn is the owner's: it never reports to NyxBot.
            let voice_turn = claimed.active_turn.as_ref().unwrap();
            assert_eq!(
                voice_turn.origin,
                crate::models::assistant_conversation::TurnOrigin::User
            );
            assert_eq!(voice_turn.voice_request_id.as_deref(), Some(request.id.as_str()));
            assert_eq!(voice_turn.report_to, None);
            assert!(!voice_turn.with_nyxbot);
        }
        assert!(matches!(
            Box::pin(engine::begin_turn_with_voice(
                db,
                &call.user_id,
                &turn(Some(&thread.id), "Request 3"),
                &state.encryption_keys,
                Some(&requests[3].id),
            ))
            .await,
            Err(crate::errors::AppError::AssistantTurnActive)
        ));
        let hidden: Vec<_> = requests[..3]
            .iter()
            .map(|request| request.task_conversation_id.clone().unwrap())
            .collect();
        assert_eq!(hidden.iter().collect::<std::collections::HashSet<_>>().len(), 3);

        super::super::assistant_voice::cancel(db, &call.user_id, &thread.id, &requests[0].id)
            .await
            .unwrap();
        let cancelled = db
            .collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .find_one(doc! {"_id":&requests[0].id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.get_str("state").unwrap(), "cancelled");
        assert!(
            db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
                .find_one(doc! {"_id":&hidden[0]})
                .await
                .unwrap()
                .unwrap()
                .get_document("active_turn")
                .unwrap()
                .get_bool("stop_requested")
                .unwrap(),
        );

        // A confirmation holds no owner-pool permit, so another request can run.
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .update_one(
                doc! {"_id":&requests[1].id},
                doc! {"$set":{"state":"awaiting_confirmation"}},
            )
            .await
            .unwrap();
        let fourth = super::super::assistant_voice::ensure_task_conversation(
            db,
            &state.encryption_keys,
            &requests[3],
        )
        .await
        .unwrap();
        Box::pin(engine::begin_turn_with_voice(
            db,
            &call.user_id,
            &turn(
                fourth.task_conversation_id.as_deref(),
                "Request 3",
            ),
            &state.encryption_keys,
            Some(&fourth.id),
        ))
        .await
        .unwrap();

        // A stale claimed task is requeued after a process restart and can be
        // claimed again; the stale hidden turn is fenced as turn_lost.
        let stale = &requests[2];
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .update_one(
                doc! {"_id":&stale.id},
                doc! {"$set":{"created_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS+1))}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&hidden[2]},
                doc! {"$set":{"active_turn.started_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS+1))}},
            )
            .await
            .unwrap();
        super::super::assistant_voice::recover(db).await.unwrap();
        assert_eq!(
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .find_one(doc! {"_id":&stale.id})
                .await
                .unwrap()
                .unwrap()
                .get_str("state")
                .unwrap(),
            "queued"
        );
        assert_eq!(
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .find_one(doc! {"_id": &stale.id})
                .await
                .unwrap()
                .unwrap()
                .get_i32("recovery_replays")
                .unwrap_or(0),
            1
        );
        let replayed = Box::pin(engine::begin_turn_with_voice(
            db,
            &call.user_id,
            &turn(Some(&hidden[2]), "Request 2"),
            &state.encryption_keys,
            Some(&stale.id),
        ))
        .await
        .unwrap();
        // The recovered replay is still owner work: no report target.
        assert_eq!(replayed.active_turn.as_ref().unwrap().report_to, None);
        assert!(!replayed.active_turn.as_ref().unwrap().with_nyxbot);
        assert_eq!(
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .find_one(doc! {"_id":&stale.id})
                .await
                .unwrap()
                .unwrap()
                .get_str("state")
                .unwrap(),
            "claimed"
        );
        // A second loss is never replayed, even when no activity was recorded.
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .update_one(
                doc! {"_id": &stale.id},
                doc! {"$set": {"created_at": bson::DateTime::from_chrono(
                    chrono::Utc::now() - chrono::Duration::seconds(
                        crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS + 1,
                    ),
                )}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &hidden[2]},
                doc! {"$set": {"active_turn.started_at": bson::DateTime::from_chrono(
                    chrono::Utc::now() - chrono::Duration::seconds(
                        crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS + 1,
                    ),
                )}},
            )
            .await
            .unwrap();
        super::super::assistant_voice::recover(db).await.unwrap();
        assert_eq!(
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .find_one(doc! {"_id": &stale.id})
                .await
                .unwrap()
                .unwrap()
                .get_str("state")
                .unwrap(),
            "cancelled"
        );
        // An activity proves the turn may have acted and is also never replayed.
        let activity_request = &requests[1];
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .update_one(
                doc! {"_id": &activity_request.id},
                doc! {"$set": {"state": "claimed", "created_at": bson::DateTime::from_chrono(
                    chrono::Utc::now() - chrono::Duration::seconds(
                        crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS + 1,
                    ),
                )}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &hidden[1]},
                doc! {
                    "$set": {"active_turn.started_at": bson::DateTime::from_chrono(
                        chrono::Utc::now() - chrono::Duration::seconds(
                            crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS + 1,
                        ),
                    )},
                    "$push": {"active_turn.activities": {
                        "id": "activity-1", "label": "calendar", "status": "completed",
                        "started_at": bson::DateTime::now(), "ended_at": bson::DateTime::now(),
                    }},
                },
            )
            .await
            .unwrap();
        super::super::assistant_voice::recover(db).await.unwrap();
        let settled = db
            .collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .find_one(doc! {"_id": &activity_request.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled.get_str("state").unwrap(), "cancelled");
        assert_eq!(settled.get_i32("recovery_replays").unwrap_or(0), 0);
        let note = db
            .collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
            .find_one(doc! {"conversation_id": &hidden[1], "turn_id": &activity_request.turn_id})
            .await
            .unwrap()
            .unwrap();
        assert!(note
            .get_str("text")
            .unwrap()
            .contains("Interrupted by a server restart after it started acting"));
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn completed_hidden_voice_results_publish_after_call_close() {
    Box::pin(async {
        let (state, thread, call) = setup("voice_result_after_close").await;
        let db = &state.db;
        let request = super::super::assistant_voice::enqueue(
            db,
            &call.user_id,
            &thread.id,
            &call.id,
            "delegation-after-close",
            "Check the calendar",
        )
        .await
        .unwrap();
        let request = super::super::assistant_voice::ensure_task_conversation(
            db,
            &state.encryption_keys,
            &request,
        )
        .await
        .unwrap();
        let task_id = request.task_conversation_id.clone().unwrap();
        db.collection::<crate::models::assistant_message::AssistantMessage>(
            crate::models::assistant_message::COLLECTION_NAME,
        )
        .insert_one(crate::models::assistant_message::AssistantMessage {
            supplemental_result_claims: Vec::new(),
            automation_work: None,
            execution_task: None,
            delegated_images: Default::default(),
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            platform_reply: None,
            platform_origin: None,
            report_to: None,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            specialist_id: None,
            steering: None,
            author: None,
            id: Uuid::new_v4().to_string(),
            conversation_id: task_id,
            user_id: call.user_id.clone(),
            seq: 1,
            turn_id: request.turn_id.clone(),
            role: "assistant".into(),
            text: "Calendar result".into(),
            status: "completed".into(),
            error_code: None,
            upstream_error_code: None,
            turn_metadata: None,
            error_detail: None,
            created_at: chrono::Utc::now(),
            activities: Vec::new(),
            activity_total: 0,
            attachments: Vec::new(),
            origin: None,
            via: None,
            voice: None,
            execution_pending: false,
        })
        .await
        .unwrap();
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .update_one(
                doc! {"_id": &request.id},
                doc! {"$set": {"state": "completed"}},
            )
            .await
            .unwrap();
        super::super::assistant_voice::publish_completed_results(&state)
            .await
            .unwrap();
        let visible = db
            .collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .find_one(doc! {
                "conversation_id": &thread.id,
                "via": "voice",
                "text": "Calendar result",
            })
            .await
            .unwrap();
        assert!(visible.is_some());
        let saved = db
            .collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .find_one(doc! {"_id": &request.id})
            .await
            .unwrap()
            .unwrap();
        assert!(saved.get_str("result_message_id").is_ok());
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn published_result_notes_select_newest_results_after_previous_turn() {
    Box::pin(async {
        let (state, thread, call) = setup("voice_result_notes_newest").await;
        let db = &state.db;
        let mut requests = Vec::new();
        for index in 0..10 {
            requests.push(
                super::super::assistant_voice::enqueue(
                    db,
                    &call.user_id,
                    &thread.id,
                    &call.id,
                    &format!("published-{index}"),
                    &format!("Request {index}"),
                )
                .await
                .unwrap(),
            );
        }
        let since = chrono::Utc::now();
        for (index, request) in requests.iter().enumerate() {
            let result_id = Uuid::new_v4().to_string();
            let result_created_at = if index < 8 {
                since - chrono::Duration::seconds(1)
            } else {
                since + chrono::Duration::milliseconds(1)
            };
            db.collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .insert_one(crate::models::assistant_message::AssistantMessage {
                supplemental_result_claims: Vec::new(),
                automation_work: None,
                execution_task: None,
                delegated_images: Default::default(),
                media_event_ids: Vec::new(),
                media_queue_notice_id: None,
                media_pending: None,
                media_bound: None,
                platform_delivery_recovery_queued: false,
                platform_reply: None,
                platform_origin: None,
                report_to: None,
                continuation_of: None,
                retry_of: None,
                retry_claimed_by: None,
                activity_count: None,
                specialist_id: None,
                steering: None,
                author: None,
                id: result_id.clone(),
                conversation_id: thread.id.clone(),
                user_id: call.user_id.clone(),
                seq: request.message_seq + 100,
                turn_id: request.turn_id.clone(),
                role: "assistant".into(),
                text: format!("Voice result {index}"),
                status: "completed".into(),
                error_code: None,
                upstream_error_code: None,
                turn_metadata: None,
                error_detail: None,
                created_at: result_created_at,
                activities: Vec::new(),
                activity_total: 0,
                attachments: Vec::new(),
                origin: None,
                via: Some("voice".into()),
                voice: None,
                execution_pending: false,
            })
            .await
            .unwrap();
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .update_one(
                    doc! {"_id": &request.id},
                    doc! {
                        "$set": {
                            "state": "completed",
                            "result_message_id": result_id,
                        }
                    },
                )
                .await
                .unwrap();
        }
        let notes = super::super::assistant_voice::published_result_notes(
            db,
            &call.user_id,
            &thread.id,
            since,
        )
        .await
        .unwrap();
        assert!(notes.contains("Voice result 8"), "{notes}");
        assert!(notes.contains("Voice result 9"), "{notes}");
        assert!(!notes.contains("Voice result 0"), "{notes}");
        assert!(!notes.contains("Voice result 7"), "{notes}");
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn control_disconnect_releases_only_the_socket_and_active_is_discoverable() {
    Box::pin(async {
        let (state, thread, call) = setup("voice_active_discovery").await;
        session::claim_stream(&state.db, &call, "socket-1")
            .await
            .unwrap();
        session::release_stream(&state.db, &call, "socket-1")
            .await
            .unwrap();
        let current = session::get(&state.db, &call.user_id, &thread.id, &call.id)
            .await
            .unwrap();
        assert!(current.live_slot);
        assert!(!current.end_requested);
        assert!(current.control_socket_until.is_some());
        assert_eq!(
            session::active_for_conversation(&state.db, &call.user_id, &thread.id)
                .await
                .unwrap()
                .unwrap()
                .id,
            call.id
        );
        db_drop(&state).await;
    })
    .await;
}

#[tokio::test]
async fn account_active_call_is_found_across_conversations_until_it_closes() {
    Box::pin(async {
        let (state, thread, call) = setup("voice_account_active").await;
        let found = session::active_for_user(&state.db, &call.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.id, call.id);
        assert_eq!(found.conversation_id, thread.id);
        assert!(
            session::active_for_user(&state.db, &Uuid::new_v4().to_string())
                .await
                .unwrap()
                .is_none(),
            "another account never sees this call"
        );
        session::close(&state.db, &call, "closed", true)
            .await
            .unwrap();
        // A confirmed close releases the account's single live slot.
        assert!(
            session::active_for_user(&state.db, &call.user_id)
                .await
                .unwrap()
                .is_none()
        );
        db_drop(&state).await;
    })
    .await;
}

async fn db_drop(state: &crate::AppState) {
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn unknown_initialization_is_reconciled_after_its_live_slot_expires() {
    Box::pin(async {
        let (state, _, call) = setup("voice_unknown_initialization").await;
        state
            .db
            .collection::<bson::Document>(CALLS)
            .update_one(
                doc! {"_id": &call.id},
                doc! {"$set": {"live_slot": false, "state": "closed",
                "lease_until": bson::DateTime::from_millis(0),
                "deadline": bson::DateTime::from_millis(0),
                "reconcile_deadline": bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        runtime::recover(&state).await.unwrap();
        let recovered = state
            .db
            .collection::<VoiceSession>(CALLS)
            .find_one(doc! {"_id": &call.id})
            .await
            .unwrap()
            .unwrap();
        assert!(recovered.billing_finalized);
        assert!(!recovered.live_slot);
        assert!(!recovered.final_usage_confirmed);
        assert_eq!(recovered.observed_seconds, 0);
        assert!(
            session::claim_orphans(&state.db, "later")
                .await
                .unwrap()
                .is_empty()
        );
        state.db.drop().await.unwrap();
    })
    .await;
}

pub(super) async fn pending_card(
    state: &crate::AppState,
    thread: &crate::models::assistant_conversation::AssistantConversation,
    call: &VoiceSession,
) -> crate::models::assistant_acknowledgement::AssistantAcknowledgement {
    use crate::services::assistant_acknowledgement_service as acks;
    let db = &state.db;
    if thread.active_turn.is_some() {
        Box::pin(engine::finish_turn(
            db,
            thread,
            &thread.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "done".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        ))
        .await
        .unwrap();
    }
    let segment = transcript::Segment {
        interrupted: false,
        fragments: Vec::new(),
        id: Uuid::new_v4().to_string(),
        speaker: transcript::Speaker::User,
        text: "Delete the selected object".into(),
        start_ms: 100,
        end_ms: 1000,
        sealed: true,
        complete: true,
    };
    transcript::persist(db, call, &segment).await.unwrap();
    let request = transcript::delegate(db, call, "delegation-1", &segment)
        .await
        .unwrap();
    let replay = transcript::delegate(db, call, "delegation-1", &segment)
        .await
        .unwrap();
    assert_eq!(request.id, replay.id);
    assert_eq!(
        db.collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
            .count_documents(doc! {"_id":&segment.id})
            .await
            .unwrap(),
        1
    );
    Box::pin(engine::begin_turn_with_voice(
        db,
        &call.user_id,
        &turn(Some(&thread.id), &segment.text),
        &state.encryption_keys,
        Some(&request.id),
    ))
    .await
    .unwrap();
    let mut authority = acks::for_key(db, &call.user_id, Some(&thread.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    // Seed a legacy owner card to exercise existing-card races and presentation.
    // Production Voice requests are separately tested to create no new cards.
    authority.execution_voice_task = false;
    Box::pin(acks::request(
        db,
        &authority,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("fixture_delete"),
            arguments: Some(&serde_json::json!({"id":"object"})),
            summary: "Delete the selected object",
            platform: false,
        },
    ))
    .await
    .unwrap()
}
fn decision_fence(
    state: &crate::AppState,
    call: &VoiceSession,
    card: &crate::models::assistant_acknowledgement::AssistantAcknowledgement,
) -> confirmation::DecisionFence {
    confirmation::DecisionFence {
        session: call.clone(),
        authority_digest: confirmation::card_digest(card),
        until_ms: chrono::Utc::now().timestamp_millis() + 60_000,
        audit_key: state.audit_chain_hmac_key.clone(),
    }
}
#[tokio::test]
async fn click_vs_voice_commits_exactly_one_continuation_and_audit_is_ids_only() {
    Box::pin(async {
        use crate::services::assistant_acknowledgement_service as acks;
        let (state, thread, call) = setup("voice_click_race").await;
        let db = &state.db;
        let card = pending_card(&state, &thread, &call).await;
        let (a, b) = tokio::join!(
            Box::pin(acks::decide(db, &call.user_id, &thread.id, &card.id, true)),
            Box::pin(acks::decide_with_voice(
                db,
                &call.user_id,
                Some(&thread.id),
                &card.id,
                true,
                acks::Decider::User,
                None,
                Some(decision_fence(&state, &call, &card))
            ))
        );
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .count_documents(doc! {"acknowledgement_id":&card.id})
                .await
                .unwrap(),
            1
        );
        let audit = db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"action":"assistant_confirmation_decided"})
            .await
            .unwrap();
        if let Some(audit) = audit {
            assert!(!audit.to_string().contains(&card.summary));
            assert!(!audit.to_string().contains("fixture_delete"));
        }
        session::close(db, &call, "closed", true).await.unwrap();
        let receipt = db
            .collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .find_one(doc! {"turn_id":&call.id})
            .await
            .unwrap()
            .unwrap();
        assert!(receipt.text.contains("Tasks:\n"));
        assert!(receipt.text.contains("Confirmation:"));
        db.drop().await.unwrap();
    })
    .await;
}
#[tokio::test]
async fn voice_decision_refuses_lost_org_access() {
    Box::pin(async {
        use crate::services::{
            assistant_acknowledgement_service as acks, org_agent_tests::Fixture,
        };
        let f = Fixture::new("voice_org_revoked").await;
        let (_, thread) = f.create().await;
        flags::set_platform_override(
            &f.state.db,
            flags::ASSISTANT_VOICE_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            &f.admin,
        )
        .await
        .unwrap();
        session::ensure_indexes(&f.state.db).await.unwrap();
        super::super::assistant_voice::ensure_indexes(&f.state.db)
            .await
            .unwrap();
        let call = session::admit(
            &f.state.db,
            &f.admin,
            &thread.id,
            &Uuid::new_v4().to_string(),
            preferences(),
            "identity".into(),
            "worker",
        )
        .await
        .unwrap();
        let card = pending_card(&f.state, &thread, &call).await;
        f.revoke(&f.admin).await;
        assert!(
            Box::pin(acks::decide_with_voice(
                &f.state.db,
                &f.admin,
                Some(&thread.id),
                &card.id,
                true,
                acks::Decider::User,
                None,
                Some(decision_fence(&f.state, &call, &card))
            ))
            .await
            .is_err()
        );
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .count_documents(doc! {"acknowledgement_id":&card.id})
                .await
                .unwrap(),
            0
        );
        f.state.db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn provider_fixture_reserves_before_create_attaches_before_sdp_and_closes_with_usage() {
    Box::pin(async {
    use axum::{Json,Router,extract::{WebSocketUpgrade,ws::Message},routing::{get,post}};
    use crate::services::billing::{BillingRouteContext,BillingIngress,NodeIntent};
    use crate::models::{service_billing::BillingMetric,usage_meter::CredentialClass};
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    let (state,thread,old)=setup("voice_start_fixture").await;
    session::close(&state.db,&old,"fixture_setup",true).await.unwrap();
    let db=state.db.clone();let attached=Arc::new(AtomicBool::new(false));let observed=attached.clone();
    let app=Router::new().route("/v1/live/sessions",post(move || {let db=db.clone();async move {
        assert_eq!(db.collection::<bson::Document>(crate::models::assistant_voice::WINDOWS).count_documents(doc!{}).await.unwrap(),1,"Reserve precedes provider create");
        Json(serde_json::json!({"session":{"id":"live_fixture"},"transport":{"sdp":"v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"}}))
    }})).route("/v1/live/sessions/live_fixture/attach",get(move |ws:WebSocketUpgrade| {let observed=observed.clone();async move {
        observed.store(true,Ordering::SeqCst);
        ws.on_upgrade(|mut socket|async move {
            while let Some(Ok(Message::Text(text)))=socket.recv().await {
                if serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"]=="session.close" {
                    socket.send(Message::Text(serde_json::json!({"type":"session.closed","usage":{"seconds":4.9}}).to_string().into())).await.unwrap();break;
                }
            }
        })
    }}));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let address=listener.local_addr().unwrap();
    let server=tokio::spawn(async move {axum::serve(listener,app).await.unwrap()});
    let billing=BillingRouteContext::new(BillingIngress::LlmProvider,Uuid::new_v4().to_string(),old.user_id.clone(),old.user_id.clone(),None,None,None,None,
        NodeIntent::Direct,"bearer".into(),CredentialClass::UserOwned,BillingMetric::VoiceSeconds,None,false);
    let id=Uuid::new_v4().to_string();
    let result=runtime::start_with_provider(&state,runtime::StartInput{execution_enrolled: false, responses_billing:None,client_key:None,user:&old.user_id,conversation:&thread.id,client_request_id:&id,
        preferences:preferences(),sdp:"v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"},"identity".into(),billing,
        openai::OpenAi::fixture(zeroize::Zeroizing::new("fixture-secret".into()),address),None).await.unwrap();
    assert!(attached.load(Ordering::SeqCst),"Sideband must attach before the SDP answer is exposed");
    assert!(result.sdp.starts_with("v=0"));
    // The fixture credential has no real catalog authority. Its next recheck
    // forces closure through the still-held original provider credential.
    tokio::time::timeout(std::time::Duration::from_secs(10),async {
        loop {
            let row=state.db.collection::<VoiceSession>(CALLS).find_one(doc!{"_id":&result.session.id}).await.unwrap().unwrap();
            if !row.live_slot {assert!(row.final_usage_confirmed);assert_eq!(row.observed_seconds,4);break}
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }).await.unwrap();
    let window=state.db.collection::<crate::models::assistant_voice::VoiceWindow>(crate::models::assistant_voice::WINDOWS)
        .find_one(doc!{"session_id":&result.session.id}).await.unwrap().unwrap();
    assert!(window.settled);assert_eq!(window.observed_seconds,4);
    server.abort();state.db.drop().await.unwrap();
}).await;
}

#[tokio::test]
async fn voice_options_use_catalog_models_voices_and_supported_protocols_only() {
    Box::pin(async {
        use crate::models::downstream_service::{test_helpers::dummy_service, PlatformKeyConfig, PlatformKeyAudience};
        let (state, thread, _) = setup("voice_catalog_options").await;
        let mut service = dummy_service();
        service.id = Uuid::new_v4().to_string();
        service.slug = "admin-openai-catalog".into();
        service.visibility = "public".into(); service.is_active = true;
        service.service_category = "connection".into(); service.requires_user_credential = true;
        service.auth_method = "bearer".into(); service.base_url = "https://api.openai.com/v1".into();
        service.platform_key = Some(PlatformKeyConfig { purpose: Default::default(), enabled: true, audience: PlatformKeyAudience::Public, allowed_owner_ids: vec![] });
        service.credential_encrypted = catalog_record::encrypt(
            &state.encryption_keys, &service.id, catalog_record::owner(&service).unwrap(), b"fixture-key",
        ).await.unwrap();
        service.secret_context_versions = catalog_record::initial_versions(&state.encryption_keys, true);
        service.inference = crate::services::inference_service::default_inference("llm-openai");
        let voice = service.inference.as_mut().unwrap().voice.as_mut().unwrap();
        voice.models[0].id = "admin-added-live-model".into();
        voice.voices.truncate(1); voice.voices[0].id = "admin-added-voice".into();
        let rows = state.db.collection::<crate::models::downstream_service::DownstreamService>(crate::models::downstream_service::COLLECTION_NAME);
        rows.insert_one(&service).await.unwrap();
        let options = super::super::assistant_voice::options(&state.db, &state.encryption_keys, &thread).await.unwrap();
        assert_eq!(options.len(), 1, "the visible catalog service must provide one model option");
        let json = serde_json::to_value(options).unwrap();
        assert_eq!(json[0]["model"], "admin-added-live-model");
        assert_eq!(json[0]["voice"]["voices"][0]["id"], "admin-added-voice");
        assert_eq!(json[0]["billing_owner"], "acting_person");
        let mut connection = test_user_service(
            "own-connection", &thread.user_id, &service.slug, "endpoint", Some(&service.id), None,
        );
        connection.api_key_id = Some("own-key".into());
        connection.auth_method = "bearer".into();
        state.db.collection(crate::models::user_endpoint::COLLECTION_NAME).insert_one(test_user_endpoint(
            "endpoint", &thread.user_id, &service.slug, &service.base_url, None, Some(&service.id),
        )).await.unwrap();
        let encrypted = key_record::encrypt(
            &state.encryption_keys, crate::models::user_api_key::COLLECTION_NAME, "own-key",
            &thread.user_id, "credential_encrypted", b"own-voice-key",
        ).await.unwrap();
        let mut versions = Default::default();
        key_record::mark_version(&mut versions, &state.encryption_keys, "credential_encrypted");
        state.db.collection::<bson::Document>(crate::models::user_api_key::COLLECTION_NAME).insert_one(doc! {
            "secret_context_versions": bson::to_bson(&versions).unwrap(),
            "_id":"own-key", "user_id":&thread.user_id, "label":"Own voice", "credential_type":"bearer",
            "credential_encrypted":bson::Binary {subtype:bson::spec::BinarySubtype::Generic,
                bytes:encrypted},
            "status":"active", "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now()
        }).await.unwrap();
        state.db.collection(crate::models::user_service::COLLECTION_NAME).insert_one(connection).await.unwrap();
        for (pricing, allowed, quoted) in [
            (bson::Bson::Null, true, false),
            (bson::Bson::Document(doc! {
                "metric":"input_tokens", "credits_per_unit":"0.001", "lago_metric_code":"input",
                "sync_status":"synced", "components":[]
            }), true, false),
            (bson::Bson::Document(doc! {
                "metric":"input_tokens", "credits_per_unit":"0.001", "lago_metric_code":"input",
                "sync_status":"pending", "components":[]
            }), false, true),
            (bson::Bson::Document(doc! {
                "metric":"voice_seconds", "credits_per_unit":"0.01", "lago_metric_code":"duration",
                "sync_status":"synced", "components":[]
            }), true, true),
            (bson::Bson::Document(doc! {
                "metric":"voice_seconds", "credits_per_unit":"0.01", "lago_metric_code":"duration",
                "sync_status":"pending", "components":[]
            }), false, true),
            (bson::Bson::Document(doc! {
                "metric":"input_tokens", "credits_per_unit":"0.001", "lago_metric_code":"input",
                "sync_status":"synced", "components":[{
                    "metric":"voice_seconds", "credits_per_unit":"0.01", "lago_metric_code":"duration",
                    "sync_status":"pending"
                }]
            }), false, true),
        ] {
            rows.update_one(doc! {"_id":&service.id}, doc! {"$set":{"billing":{
                "platform_billable":true, "byok_pricing":&pricing
            }}}).await.unwrap();
            let options = super::super::assistant_voice::options(&state.db, &state.encryption_keys, &thread).await.unwrap();
            let json = serde_json::to_value(options).unwrap();
            let own = json.as_array().unwrap().iter().find(|o| o["key_source"] == "own").unwrap();
            assert_eq!(own["available"], allowed);
            assert_eq!(own["pricing"].is_null(), !quoted);
            if !allowed { assert_eq!(own["unavailable_reason"], "duration_tariff_unavailable"); }
            let platform = json.as_array().unwrap().iter().find(|o| o["key_source"] == "platform").unwrap();
            assert_eq!(platform["available"], false);
            assert_eq!(platform["unavailable_reason"], "provider_rollout_pending");
        }
        rows.update_one(doc! {"_id": &service.id}, doc! {"$set":{"inference.voice.protocol":"xai_realtime", "inference.voice.usage_source":"server_measured"},"$unset":{"inference.voice.delegation_model":""}}).await.unwrap();
        assert!(super::super::assistant_voice::options(&state.db, &state.encryption_keys, &thread).await.unwrap().is_empty());
        flags::set_platform_override(&state.db, flags::VOICE_GROK_FLAG_KEY, &flags::FlagTarget::Global, true, &thread.user_id).await.unwrap();
        // A protocol switch cannot redirect credentials to the old provider origin.
        assert!(super::super::assistant_voice::options(&state.db, &state.encryption_keys, &thread).await.unwrap().is_empty());
        rows.update_one(doc! {"_id": &service.id}, doc! {"$set":{"base_url":"https://api.x.ai/v1", "billing.byok_pricing":bson::Bson::Null}}).await.unwrap();
        state.db.collection::<bson::Document>(crate::models::user_endpoint::COLLECTION_NAME)
            .update_one(doc! {"_id":"endpoint"}, doc! {"$set":{"url":"https://api.x.ai/v1"}}).await.unwrap();
        let grok_options=serde_json::to_value(super::super::assistant_voice::options(&state.db, &state.encryption_keys, &thread).await.unwrap()).unwrap();
        let own=grok_options.as_array().unwrap().iter().find(|o|o["key_source"]=="own").unwrap();
        assert_eq!(own["model"],"admin-added-live-model");
        assert_eq!(own["voice"]["protocol"],"xai_realtime");
        assert_eq!(own["available"],true);
        let mut automatic=preferences(); automatic.service_id=service.id.clone(); automatic.model="admin-added-live-model".into();
        automatic.voice=Some("admin-added-voice".into()); automatic.input_mode=VoiceInputMode::Automatic;
        assert!(matches!(Box::pin(credentials::resolve(&state,&thread.user_id,&thread.id,&automatic)).await,Err(crate::errors::AppError::ValidationError(_))));
        rows.update_one(doc! {"_id": &service.id}, doc! {"$set":{"inference.voice":bson::Bson::Null,"inference.realtime":true}}).await.unwrap();
        assert!(super::super::assistant_voice::options(&state.db, &state.encryption_keys, &thread).await.unwrap().is_empty());
        state.db.drop().await.unwrap();
    }).await;
}

#[test]
fn duration_billing_requires_synced_authored_prices_and_meters_unpriced_byok() {
    use crate::models::service_billing::{
        BillingMetric, LanePriceComponent, LanePricing, PricingSyncStatus, ServiceBilling,
    };
    use credentials::duration_billing;
    let lane = LanePricing {
        model_prices: Vec::new(),
        metric: BillingMetric::InputTokens,
        credits_per_unit: "0.001".into(),
        lago_metric_code: "input".into(),
        sync_status: PricingSyncStatus::Synced,
        sync_error: None,
        components: vec![LanePriceComponent {
            metric: BillingMetric::VoiceSeconds,
            credits_per_unit: "0.01".into(),
            lago_metric_code: "duration".into(),
            sync_status: PricingSyncStatus::Synced,
            sync_error: None,
        }],
        operations: vec![],
    };
    assert!(
        duration_billing(&VoiceKeySource::Own, None)
            .unwrap()
            .is_none()
    );
    assert!(duration_billing(&VoiceKeySource::Platform, None).is_err());
    let legacy = crate::models::service_billing::ServiceBilling {
        platform_billable: true,
        ..Default::default()
    };
    assert!(
        duration_billing(&VoiceKeySource::Own, Some(&legacy))
            .unwrap()
            .is_none()
    );
    assert!(duration_billing(&VoiceKeySource::Platform, Some(&legacy)).is_err());
    for source in [VoiceKeySource::Own, VoiceKeySource::Platform] {
        for (primary, component, allowed) in [
            (PricingSyncStatus::Synced, PricingSyncStatus::Synced, true),
            (PricingSyncStatus::Pending, PricingSyncStatus::Synced, false),
            (PricingSyncStatus::Synced, PricingSyncStatus::Pending, false),
            (PricingSyncStatus::Failed, PricingSyncStatus::Synced, false),
            (PricingSyncStatus::Synced, PricingSyncStatus::Failed, false),
        ] {
            let mut configured = lane.clone();
            configured.sync_status = primary;
            configured.components[0].sync_status = component;
            let mut billing = ServiceBilling::default();
            match source {
                VoiceKeySource::Own => billing.byok_pricing = Some(configured),
                VoiceKeySource::Platform => billing.platform_key_pricing = Some(configured),
            }
            assert_eq!(duration_billing(&source, Some(&billing)).is_ok(), allowed);
        }
    }
    let mut billing = ServiceBilling {
        byok_pricing: Some(lane.clone()),
        ..Default::default()
    };
    assert!(
        duration_billing(&VoiceKeySource::Own, Some(&billing))
            .unwrap()
            .is_some()
    );
    assert!(duration_billing(&VoiceKeySource::Platform, Some(&billing)).is_err());
    billing.byok_pricing.as_mut().unwrap().components.clear();
    assert!(
        duration_billing(&VoiceKeySource::Own, Some(&billing))
            .unwrap()
            .is_none()
    );
    let mut platform_text = billing.clone();
    platform_text.platform_key_pricing = platform_text.byok_pricing.take();
    assert!(duration_billing(&VoiceKeySource::Platform, Some(&platform_text)).is_err());
    for status in [PricingSyncStatus::Pending, PricingSyncStatus::Failed] {
        billing.byok_pricing.as_mut().unwrap().sync_status = status;
        assert!(duration_billing(&VoiceKeySource::Own, Some(&billing)).is_err());
    }
    billing.byok_pricing.as_mut().unwrap().sync_status = PricingSyncStatus::Synced;
    billing.byok_pricing.as_mut().unwrap().metric = BillingMetric::VoiceSeconds;
    assert!(duration_billing(&VoiceKeySource::Own, Some(&billing)).is_ok());
    billing.byok_pricing = None;
    billing.platform_key_pricing = Some(lane);
    assert!(
        duration_billing(&VoiceKeySource::Own, Some(&billing))
            .unwrap()
            .is_none()
    );
    assert!(duration_billing(&VoiceKeySource::Platform, Some(&billing)).is_ok());
}

#[tokio::test]
async fn voice_attach_failure_is_audited_and_recovery_retries_close_without_recreating() {
    Box::pin(async {
        use axum::{Json, Router, extract::{WebSocketUpgrade, ws::Message}, response::IntoResponse, routing::{get, post}, http::StatusCode};
        use crate::services::billing::{BillingRouteContext, BillingIngress, NodeIntent};
        use crate::models::{service_billing::BillingMetric, usage_meter::CredentialClass};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let (state, thread, old)=setup("voice_start_attach_failure").await;
        session::close(&state.db,&old,"fixture_setup",true).await.unwrap();
        let creates=Arc::new(AtomicUsize::new(0));let posts=creates.clone();
        let attempts=Arc::new(AtomicUsize::new(0));let connects=attempts.clone();
        let app=Router::new().route("/v1/live/sessions",post(move || {let posts=posts.clone();async move {
            posts.fetch_add(1,Ordering::SeqCst);
            (StatusCode::CREATED,Json(serde_json::json!({"session":{"id":"live_fixture"},"transport":{"type":"webrtc","sdp":"v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"}})))
        }})).route("/v1/live/sessions/live_fixture/attach",get(move |ws:WebSocketUpgrade|{let connects=connects.clone();async move {
            if connects.fetch_add(1,Ordering::SeqCst)<2 { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
            ws.on_upgrade(|mut socket|async move {
                let Some(Ok(Message::Text(text)))=socket.recv().await else {panic!("close expected")};
                assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"],"session.close");
                socket.send(Message::Text(serde_json::json!({"type":"session.closed","usage":{"seconds":4.9}}).to_string().into())).await.unwrap();
            })
        }}));
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let address=listener.local_addr().unwrap();
        let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap()});
        let billing=BillingRouteContext::new(BillingIngress::LlmProvider,Uuid::new_v4().to_string(),old.user_id.clone(),old.user_id.clone(),None,None,None,None,NodeIntent::Direct,"bearer".into(),CredentialClass::UserOwned,BillingMetric::VoiceSeconds,None,false);
        let id=Uuid::new_v4().to_string();
        let result=runtime::start_with_provider(&state,runtime::StartInput{execution_enrolled: false, responses_billing:None,client_key:None,user:&old.user_id,conversation:&thread.id,client_request_id:&id,preferences:preferences(),sdp:"v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"},"identity".into(),billing,openai::OpenAi::fixture(zeroize::Zeroizing::new("fixture-secret".into()),address),None).await;
        let result=diagnostics::finish(&state.db,&old.user_id,result,crate::errors::voice_start::Stage::Transport).await;
        let error=result.err().unwrap();
        assert_eq!(error.response_body().details.unwrap()["reason"],"transport:503");
        let row=state.db.collection::<VoiceSession>(CALLS).find_one(doc!{"client_request_id":&id}).await.unwrap().unwrap();
        assert_eq!(row.provider_session_id.as_deref(),Some("live_fixture"));
        assert!(!row.final_usage_confirmed && row.live_slot);
        assert_eq!(row.observed_seconds,0,"Never invent a billed duration");
        assert_eq!(row.end_reason.as_deref(),Some("close_unconfirmed"));
        assert!(row.startup_failed);
        let audits=state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
        assert_eq!(audits.count_documents(doc!{"event_type":"assistant_voice_start_failed"}).await.unwrap(),1);
        assert_eq!(audits.count_documents(doc!{"event_type":"assistant_voice_close_unconfirmed"}).await.unwrap(),1);
        state.db.collection::<VoiceSession>(CALLS).update_one(doc!{"_id":&row.id},doc!{"$set":{"lease_until":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
        let mut recovered=session::claim_orphans(&state.db,&state.replica_identity.generation_id).await.unwrap().into_iter().find(|r|r.id==row.id).unwrap();
        let provider=openai::OpenAi::fixture(zeroize::Zeroizing::new("fixture-secret".into()),address);
        assert!(runtime::retry_provider_close(&state,&mut recovered,&provider,"live_fixture").await);
        assert_eq!(recovered.observed_seconds,4);
        session::close(&state.db, &recovered, "recovered", true)
            .await
            .unwrap();
        let receipt = state
            .db
            .collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .find_one(doc! {"turn_id": &recovered.id, "via": "voice"})
            .await
            .unwrap()
            .unwrap();
        assert!(receipt.text.contains("The voice call could not start."));
        assert_eq!(creates.load(Ordering::SeqCst),1);
        assert_eq!(attempts.load(Ordering::SeqCst),3);
        server.abort();state.db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn voice_start_diagnostics_audit_every_stage_once_with_ids_and_codes_only() {
    Box::pin(async {
        use crate::errors::{AppError, voice_start::Stage};
        let db = connect_transaction_test_database("voice_start_diagnostics").await;
        let user = Uuid::new_v4().to_string();
        for stage in [Stage::Flag,Stage::Thread,Stage::Origin,Stage::Credential,Stage::BillingReservation,Stage::ProviderCreate,Stage::ProviderAnswer,Stage::Transport] {
            let error = stage.error(AppError::Internal("DO-NOT-EXPOSE credential SDP".into()));
            let failure = diagnostics::finish::<()>(&db,&user,Err(error),Stage::Transport).await.unwrap_err();
            assert_eq!(failure.response_body().details.unwrap()["stage"],stage.as_str());
            let rows = db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
            assert_eq!(rows.count_documents(doc!{"event_type":"assistant_voice_start_failed","event_data.stage":stage.as_str()}).await.unwrap(),1);
            let row=rows.find_one(doc!{"event_data.stage":stage.as_str()}).await.unwrap().unwrap();
            let text=serde_json::to_string(&row).unwrap();
            assert!(!text.contains("DO-NOT-EXPOSE") && !text.contains("credential SDP"));
            assert_eq!(row.get_str("user_id").unwrap(),user);
        }
        db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn cross_thread_voice_settlement_publishes_once_under_racing_publishers() {
    Box::pin(async {
        use crate::services::assistant_voice as voice;
        let (state, visible, call) = setup("voice_status_settlement").await;
        let db = &state.db;
        let request = voice::enqueue(db, &call.user_id, &visible.id, &call.id, "services", "List connected services").await.unwrap();
        let request = voice::ensure_task_conversation(db, &state.encryption_keys, &request).await.unwrap();
        let hidden = Box::pin(engine::begin_turn_with_voice(db, &call.user_id,
            &turn(request.task_conversation_id.as_deref(), "List connected services"), &state.encryption_keys, Some(&request.id))).await.unwrap();
        Box::pin(engine::finish_turn(db, &hidden, &hidden.credential_api_key_id, &Uuid::new_v4().to_string(),
            &engine::TurnResult { text: "Connected services: Calendar and Drive.".into(), session_id: None, response_id: None, error: None })).await.unwrap();
        let request = voice::get(db, &call.user_id, &visible.id, &request.id).await.unwrap();
        assert_eq!(request.state, crate::models::assistant_voice::RequestState::Completed);
        let source = voice::result_message(db, &request).await.unwrap().unwrap();
        let (a, b) = tokio::join!(voice::publish_result(&state, &request, &source), voice::publish_result(&state, &request, &source));
        let id = a.unwrap().unwrap();
        assert_eq!(b.unwrap().as_deref(), Some(id.as_str()));
        voice::publish_completed_results(&state).await.unwrap();
        assert_eq!(db.collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
            .count_documents(doc!{"conversation_id":&visible.id,"turn_id":&request.turn_id,"role":"assistant"}).await.unwrap(), 1);
        let result = db.collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME).find_one(doc!{"_id":&id}).await.unwrap().unwrap();
        assert_eq!(result.get_str("text").unwrap(), "Connected services: Calendar and Drive.");
        db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn cross_thread_voice_expiry_without_hidden_reply_is_delivered_once() {
    Box::pin(async {
        use crate::services::assistant_voice as voice;
        let (state, thread, call) = setup("voice_expired_result").await;
        let db = &state.db;
        let request = voice::enqueue(db, &call.user_id, &thread.id, &call.id, "expires", "List connected services").await.unwrap();
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc!{"_id":&request.id},
            doc!{"$set":{"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
        crate::handlers::assistant_voice::sweep(&state).await.unwrap();
        crate::handlers::assistant_voice::sweep(&state).await.unwrap();
        let saved = voice::get(db, &call.user_id, &thread.id, &request.id).await.unwrap();
        assert_eq!(saved.state, crate::models::assistant_voice::RequestState::Cancelled);
        assert_eq!(saved.terminal_error_code.as_deref(), Some("voice_request_expired"));
        let result = voice::result_message(db, &saved).await.unwrap().unwrap();
        assert_eq!(saved.result_message_id.as_deref(), Some(result.id.as_str()));
        assert_eq!(result.error_code.as_deref(), Some("voice_request_expired"));
        assert_eq!(db.collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
            .count_documents(doc!{"conversation_id":&thread.id,"turn_id":&request.turn_id,"role":"assistant"}).await.unwrap(),1);
        // Old replicas only wrote state:cancelled. Their rows still get a safe result.
        let legacy = voice::enqueue(db, &call.user_id, &thread.id, &call.id, "legacy-cancel", "Another request").await.unwrap();
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc!{"_id":&legacy.id},
            doc!{"$set":{"state":"cancelled"},"$unset":{"terminal_error_code":""}}).await.unwrap();
        voice::publish_completed_results(&state).await.unwrap();
        assert!(voice::get(db, &call.user_id, &thread.id, &legacy.id).await.unwrap().result_message_id.is_some());
        // A task thread can be allocated before admission fails. Its failure
        // receipt still has to be discoverable from another owner thread.
        let hidden = voice::enqueue(db,&call.user_id,&thread.id,&call.id,"expires-hidden","List connected services").await.unwrap();
        let hidden = voice::ensure_task_conversation(db,&state.encryption_keys,&hidden).await.unwrap();
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc!{"_id":&hidden.id},
            doc!{"$set":{"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
        crate::handlers::assistant_voice::sweep(&state).await.unwrap();
        let observer = Box::pin(engine::begin_turn(db,&call.user_id,&turn(None,"What happened?"),&state.encryption_keys)).await.unwrap();
        let chat = crate::services::assistant_acknowledgement_service::for_key(db,&call.user_id,Some(&observer.credential_api_key_id)).await.unwrap().unwrap();
        let page = crate::services::assistant_task_status::read(db,&chat,&serde_json::json!({"thread_id":thread.id,"turn_id":hidden.turn_id})).await.unwrap();
        assert_eq!(page["tasks"].as_array().unwrap().len(),1);
        assert_eq!(page["tasks"][0]["state"],"failed");
        assert_eq!(page["tasks"][0]["error_code"],"voice_request_expired");
        assert_eq!(page["tasks"][0]["execution_thread_id"],hidden.task_conversation_id.unwrap());
        assert!(page["tasks"][0]["result_message_id"].is_string());
        assert!(page["tasks"][0]["execution_result_message_id"].is_null());
        assert!(page["tasks"][0]["started_at"].is_null());
        db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn cross_thread_status_correlates_voice_queue_execution_steps_and_result() {
    Box::pin(async {
        use crate::services::{assistant_voice as voice, assistant_task_status as status, assistant_acknowledgement_service as acks};
        let (state, visible, call) = setup("voice_cross_thread_status").await;
        let db = &state.db;
        let observer = Box::pin(engine::begin_turn(db, &call.user_id, &turn(None, "How is my other task doing?"), &state.encryption_keys)).await.unwrap();
        let chat = acks::for_key(db, &call.user_id, Some(&observer.credential_api_key_id)).await.unwrap().unwrap();
        let request = voice::enqueue(db, &call.user_id, &visible.id, &call.id, "status", "List connected services").await.unwrap();
        let args = serde_json::json!({"thread_id": visible.id, "turn_id": request.turn_id});
        let page = status::read(db, &chat, &args).await.unwrap();
        assert_eq!(page["tasks"][0]["state"], "queued");
        let request = voice::ensure_task_conversation(db, &state.encryption_keys, &request).await.unwrap();
        let hidden = Box::pin(engine::begin_turn_with_voice(db, &call.user_id, &turn(request.task_conversation_id.as_deref(), "List connected services"), &state.encryption_keys, Some(&request.id))).await.unwrap();
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME).update_one(doc!{"_id":&hidden.id},
            doc!{"$push":{"active_turn.activities":{"id":"activity","label":"nyx__list_connected_services","status":"completed", "digest":"must-not-be-returned",
                "started_at":bson::DateTime::now(),"ended_at":bson::DateTime::now()}}}).await.unwrap();
        let page = status::read(db, &chat, &args).await.unwrap();
        assert_eq!(page["tasks"][0]["state"], "running");
        assert_eq!(page["tasks"][0]["thread_id"], visible.id);
        assert_eq!(page["tasks"][0]["execution_thread_id"], hidden.id);
        assert_eq!(page["tasks"][0]["request_id"], request.id);
        assert_eq!(page["tasks"][0]["last_completed_step"]["label"], "nyx__list_connected_services");
        assert!(!page.to_string().contains("must-not-be-returned"));
        // A live acknowledgement is execution evidence, independently of tool arguments.
        db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME).insert_one(doc!{
            "_id":"pending-status-card","conversation_id":&hidden.id,"user_id":&call.user_id,"creation_turn_id":&request.turn_id,
            "status":"pending","created_at":bson::DateTime::now(),"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::minutes(1)),
            "arguments":"secret-card-arguments"}).await.unwrap();
        let page = status::read(db, &chat, &args).await.unwrap();
        assert_eq!(page["tasks"][0]["state"], "awaiting_acknowledgement");
        assert!(!page.to_string().contains("secret-card-arguments"));
        db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME).delete_one(doc!{"_id":"pending-status-card"}).await.unwrap();
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME).update_one(doc!{"_id":&hidden.id},
            doc!{"$set":{"active_turn.heartbeat_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::minutes(2))}}).await.unwrap();
        assert_eq!(status::read(db,&chat,&args).await.unwrap()["tasks"][0]["state"],"unknown");
        Box::pin(engine::finish_turn(db, &hidden, &hidden.credential_api_key_id, &Uuid::new_v4().to_string(),
            &engine::TurnResult{text:"Connected: Calendar and Drive".into(),session_id:None,response_id:None,error:None})).await.unwrap();
        let before_publication = status::read(db, &chat, &args).await.unwrap();
        assert!(before_publication["tasks"][0]["result_message_id"].is_null());
        assert!(before_publication["tasks"][0]["execution_result_message_id"].is_string());
        voice::publish_completed_results(&state).await.unwrap();
        let page = status::read(db, &chat, &args).await.unwrap();
        assert_eq!(page["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(page["tasks"][0]["state"], "completed");
        assert_eq!(page["tasks"][0]["result_excerpt"], "Connected: Calendar and Drive");
        assert!(page["tasks"][0]["started_at"].is_string());
        assert!(page["tasks"][0]["settled_at"].is_string());
        assert!(page["tasks"][0]["result_message_id"].is_string());
        // A prior answer cannot settle a still-claimed task or an expired card.
        for pending in ["claimed", "awaiting_confirmation"] {
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc! {"_id":&request.id},
                doc! {"$set":{"state":pending,"async_operation_pending":false}}).await.unwrap();
            let page=status::read(db,&chat,&args).await.unwrap();
            assert_eq!(page["tasks"][0]["state"],"unknown");
            assert!(page["tasks"][0]["result_excerpt"].is_null());
        }
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc! {"_id":&request.id},
            doc! {"$set":{"state":"cancelled"}}).await.unwrap();
        let stopped=status::read(db,&chat,&args).await.unwrap();
        assert_eq!(stopped["tasks"][0]["state"],"stopped");
        assert!(stopped["tasks"][0]["settled_at"].is_null());
        // A saved submit acknowledgement does not prove an async job completed.
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc! {"_id":&request.id},
            doc! {"$set":{"state":"claimed","async_operation_pending":true}}).await.unwrap();
        let pending=status::read(db,&chat,&args).await.unwrap();
        assert_eq!(pending["tasks"][0]["state"],"unknown");
        assert!(pending["tasks"][0]["result_excerpt"].is_null());
        // An event turn takes over the request correlation; omit the old reply.
        db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS).update_one(doc! {"_id":&request.id},
            doc! {"$set":{"turn_id":"async-completion-turn"}}).await.unwrap();
        assert!(status::read(db,&chat,&args).await.unwrap()["tasks"].as_array().unwrap().is_empty());
        db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn cross_thread_status_refuses_guests_stale_keys_and_other_owners_or_agents() {
    Box::pin(async {
        use crate::services::{
            assistant_acknowledgement_service as acks, assistant_task_status as status,
        };
        let (state, thread, call) = setup("voice_status_scope").await;
        let db = &state.db;
        let mut chat = acks::for_key(db, &call.user_id, Some(&thread.credential_api_key_id))
            .await
            .unwrap()
            .unwrap();
        let args = serde_json::json!({});
        let prepared = crate::services::assistant_instruction_context::Prepared::new(
            &[7; 32],
            &thread,
            None,
            &[],
        )
        .unwrap();
        assert!(prepared.instructions().contains(status::GUIDANCE));
        let mut guest_thread = thread.clone();
        guest_thread.guest_turn = true;
        assert!(
            !crate::services::assistant_instruction_context::Prepared::new(
                &[7; 32],
                &guest_thread,
                None,
                &[]
            )
            .unwrap()
            .instructions()
            .contains(status::GUIDANCE)
        );
        chat.guest = true;
        assert!(
            !crate::services::assistant_account_tools::virtual_service(&chat)
                .endpoints
                .iter()
                .any(|e| e.name == "task_status")
        );
        assert!(status::read(db, &chat, &args).await.is_err());
        chat.guest = false;
        let correct_key = chat.api_key_id.clone();
        chat.api_key_id = "rotated-key".into();
        assert!(status::read(db, &chat, &args).await.is_err());
        chat.api_key_id = correct_key;
        for (id, owner, agent, guest) in [
            (
                "other-owner",
                "different-owner",
                chat.agent_id.as_str(),
                false,
            ),
            (
                "other-agent",
                call.user_id.as_str(),
                "different-agent",
                false,
            ),
            (
                "guest-thread",
                call.user_id.as_str(),
                chat.agent_id.as_str(),
                true,
            ),
        ] {
            let mut other = thread.clone();
            other.id = id.into();
            other.user_id = owner.into();
            other.agent_id = Some(agent.into());
            other.guest_turn = guest;
            db.collection(crate::models::assistant_conversation::COLLECTION_NAME)
                .insert_one(other)
                .await
                .unwrap();
        }
        assert!(
            status::read(db, &chat, &args).await.unwrap()["tasks"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &thread.id},
                doc! {"$set": {"group_id": "shared-group"}},
            )
            .await
            .unwrap();
        assert!(status::read(db, &chat, &args).await.is_err());
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &thread.id},
                doc! {"$set": {"group_id": bson::Bson::Null}},
            )
            .await
            .unwrap();
        chat.turn_id = Some("previous-turn".into());
        assert!(status::read(db, &chat, &args).await.is_err());
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn cross_thread_status_reports_failed_stopped_and_bounds_results() {
    Box::pin(async {
        use crate::services::{
            assistant_acknowledgement_service as acks, assistant_task_status as status,
        };
        let (state, observer, call) = setup("voice_status_terminal").await;
        let db = &state.db;
        let chat = acks::for_key(db, &call.user_id, Some(&observer.credential_api_key_id))
            .await
            .unwrap()
            .unwrap();
        for (code, expected) in [("turn_timeout", "failed"), ("cancelled", "stopped")] {
            let row = Box::pin(engine::begin_turn(
                db,
                &call.user_id,
                &turn(None, "A task"),
                &state.encryption_keys,
            ))
            .await
            .unwrap();
            let id = row.active_turn.as_ref().unwrap().turn_id.clone();
            Box::pin(engine::finish_turn(
                db,
                &row,
                &row.credential_api_key_id,
                &Uuid::new_v4().to_string(),
                &engine::TurnResult {
                    text: "".into(),
                    session_id: None,
                    response_id: None,
                    error: Some(engine::TurnError::new(code)),
                },
            ))
            .await
            .unwrap();
            let page = status::read(
                db,
                &chat,
                &serde_json::json!({"thread_id":row.id,"turn_id":id}),
            )
            .await
            .unwrap();
            assert_eq!(page["tasks"][0]["state"], expected);
            assert_eq!(page["tasks"][0]["error_code"], code);
            assert!(page["tasks"][0]["last_update_at"].is_string());
            assert!(page["tasks"][0]["settled_at"].is_string());
        }
        let page = status::read(db, &chat, &serde_json::json!({"limit":1}))
            .await
            .unwrap();
        assert_eq!(page["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(page["truncated"], true);
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn cross_thread_voice_legacy_visible_reply_is_adopted_without_duplicate() {
    Box::pin(async {
        use crate::services::assistant_voice as voice;
        let (state, thread, call)=setup("voice_status_legacy_reply").await;
        let db=&state.db;
        Box::pin(engine::finish_turn(db,&thread,&thread.credential_api_key_id,&Uuid::new_v4().to_string(),
            &engine::TurnResult{text:"Initial response".into(),session_id:None,response_id:None,error:None})).await.unwrap();
        let request=voice::enqueue(db,&call.user_id,&thread.id,&call.id,"legacy-visible","List services").await.unwrap();
        let running=Box::pin(engine::begin_turn_with_voice(db,&call.user_id,&turn(Some(&thread.id),"List services"),&state.encryption_keys,Some(&request.id))).await.unwrap();
        let message=Uuid::new_v4().to_string();
        Box::pin(engine::finish_turn(db,&running,&running.credential_api_key_id,&message,
            &engine::TurnResult{text:"Calendar".into(),session_id:None,response_id:None,error:None})).await.unwrap();
        voice::publish_completed_results(&state).await.unwrap();
        voice::publish_completed_results(&state).await.unwrap();
        let saved=voice::get(db,&call.user_id,&thread.id,&request.id).await.unwrap();
        assert_eq!(saved.result_message_id.as_deref(),Some(message.as_str()));
        assert_eq!(db.collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
            .count_documents(doc!{"conversation_id":&thread.id,"turn_id":&request.turn_id,"role":"assistant"}).await.unwrap(),1);
        db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn cross_thread_voice_stop_waits_for_the_workers_final_reply() {
    Box::pin(async {
        use crate::services::assistant_voice as voice;
        let (state, thread, call) = setup("voice_status_stop_race").await;
        let db = &state.db;
        let request = voice::enqueue(
            db,
            &call.user_id,
            &thread.id,
            &call.id,
            "stop-race",
            "List services",
        )
        .await
        .unwrap();
        let request = voice::ensure_task_conversation(db, &state.encryption_keys, &request)
            .await
            .unwrap();
        let running = Box::pin(engine::begin_turn_with_voice(
            db,
            &call.user_id,
            &turn(request.task_conversation_id.as_deref(), "List services"),
            &state.encryption_keys,
            Some(&request.id),
        ))
        .await
        .unwrap();
        voice::cancel(db, &call.user_id, &thread.id, &request.id)
            .await
            .unwrap();
        voice::publish_completed_results(&state).await.unwrap();
        assert!(
            voice::get(db, &call.user_id, &thread.id, &request.id)
                .await
                .unwrap()
                .result_message_id
                .is_none()
        );
        Box::pin(engine::finish_turn(
            db,
            &running,
            &running.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "Partial result before Stop".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        ))
        .await
        .unwrap();
        voice::publish_completed_results(&state).await.unwrap();
        let saved = voice::get(db, &call.user_id, &thread.id, &request.id)
            .await
            .unwrap();
        let result = db
            .collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":saved.result_message_id.unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.text, "Partial result before Stop");
        assert_eq!(result.error_code.as_deref(), Some("cancelled"));
        db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn voice_2142_failed_hidden_task_retries_visible_input_with_completed_action_fence() {
    Box::pin(async {
        use crate::services::assistant_voice as voice;
        let (state, visible, call) = setup("voice_2142_retry").await;
        let db = &state.db;
        Box::pin(engine::finish_turn(db,&visible,&visible.credential_api_key_id,&Uuid::new_v4().to_string(),
            &engine::TurnResult{text:"Ready".into(),session_id:None,response_id:None,error:None})).await.unwrap();
        let request = voice::enqueue(db,&call.user_id,&visible.id,&call.id,"inspect","Inspect this page").await.unwrap();
        // Existing production transcript rows predate the admitted-input origin.
        db.collection::<bson::Document>("assistant_messages").update_one(doc!{"_id":&request.message_id},doc!{"$set":{"origin":bson::Bson::Null}}).await.unwrap();
        let request = voice::ensure_task_conversation(db,&state.encryption_keys,&request).await.unwrap();
        let hidden = Box::pin(engine::begin_turn_with_voice(db,&call.user_id,&turn(request.task_conversation_id.as_deref(),"Inspect this page"),&state.encryption_keys,Some(&request.id))).await.unwrap();
        db.collection::<bson::Document>("assistant_conversations").update_one(doc!{"_id":&hidden.id},doc!{"$set":{
            "active_turn.activities":[{"id":"action-1","label":"Inspect page","digest":"completed-computer-action","status":"completed","started_at":bson::DateTime::now()}],
            "active_turn.activity_count":1_i64,"active_turn.activity_total":1_i64,
        }}).await.unwrap();
        Box::pin(engine::finish_turn(db,&hidden,&hidden.credential_api_key_id,&Uuid::new_v4().to_string(),
            &engine::TurnResult{text:"Task interrupted".into(),session_id:None,response_id:None,error:Some(engine::TurnError::internal("model_authority_changed","model_proxy"))})).await.unwrap();
        let failed = voice::get(db,&call.user_id,&visible.id,&request.id).await.unwrap();
        assert_eq!(voice::request_outcome(&failed),Some("failed"));
        let source=voice::result_message(db,&failed).await.unwrap().unwrap();
        let published=voice::publish_result(&state,&failed,&source).await.unwrap().unwrap();
        let preview=engine::recovery_for_message(db,&call.user_id,&visible.id,&published).await.unwrap();
        assert_eq!(preview.status,"available");
        assert_eq!(preview.text.as_deref(),Some("Inspect this page"));
        let mut retry=turn(Some(&visible.id),"Inspect this page");
        retry.retry_of=Some(request.turn_id.clone());
        // A legacy replica can only mark the hidden message. That still fences
        // visible Retry; a refused attempt must roll back its other claims.
        let messages=db.collection::<bson::Document>("assistant_messages");
        messages.update_one(doc!{"_id":&source.id},doc!{"$set":{"retry_claimed_by":"legacy-retry"}}).await.unwrap();
        assert!(Box::pin(engine::begin_turn(db,&call.user_id,&retry,&state.encryption_keys)).await.is_err());
        messages.update_one(doc!{"_id":&source.id},doc!{"$unset":{"retry_claimed_by":""}}).await.unwrap();
        let resumed=Box::pin(engine::begin_turn(db,&call.user_id,&retry,&state.encryption_keys)).await.unwrap();
        assert!(engine::retry_duplicate(db,&call.user_id,&visible.id,&resumed.active_turn.as_ref().unwrap().turn_id,"completed-computer-action").await.unwrap());
        let claimed=messages.find_one(doc!{"_id":&source.id}).await.unwrap().unwrap();
        assert_eq!(claimed.get_str("retry_claimed_by").unwrap(),resumed.active_turn.as_ref().unwrap().turn_id);
        // A hidden-thread retry cannot independently consume the same task.
        retry.conversation_id=Some(hidden.id.clone());
        assert!(Box::pin(engine::begin_turn(db,&call.user_id,&retry,&state.encryption_keys)).await.is_err());
    }).await;
}

#[tokio::test]
async fn voice_2142_user_stop_remains_cancelled() {
    Box::pin(async {
        use crate::services::assistant_voice as voice;
        let (state, visible, call) = setup("voice_2142_stop").await;
        let request = voice::enqueue(
            &state.db,
            &call.user_id,
            &visible.id,
            &call.id,
            "stop",
            "Inspect this page",
        )
        .await
        .unwrap();
        let request = voice::ensure_task_conversation(&state.db, &state.encryption_keys, &request)
            .await
            .unwrap();
        let hidden = Box::pin(engine::begin_turn_with_voice(
            &state.db,
            &call.user_id,
            &turn(request.task_conversation_id.as_deref(), "Inspect this page"),
            &state.encryption_keys,
            Some(&request.id),
        ))
        .await
        .unwrap();
        Box::pin(engine::finish_turn(
            &state.db,
            &hidden,
            &hidden.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: String::new(),
                session_id: None,
                response_id: None,
                error: Some(engine::TurnError::internal("cancelled", "stop")),
            },
        ))
        .await
        .unwrap();
        let stopped = voice::get(&state.db, &call.user_id, &visible.id, &request.id)
            .await
            .unwrap();
        assert_eq!(voice::request_outcome(&stopped), Some("cancelled"));
    })
    .await;
}

#[tokio::test]
async fn execution_permission_voice_hidden_task_retains_root_and_cancellation() {
    for global in [false, true] {
        use crate::services::{
            assistant_voice as voice, execution_permission_dispatch::phase_b_tests,
        };
        let (state, visible, mut call) = setup("execution_voice_root").await;
        phase_b_tests::enroll_cohort(&state.db, &visible.user_id, global).await;
        assert!(
            crate::mw::auth::api_key_auth_user_for_voice(&state.db, &visible)
                .await
                .unwrap()
                .execution_permission
                .is_none(),
            "live voice remains excluded"
        );
        call.execution_enrolled = true;
        let segment = transcript::Segment {
            interrupted: false,
            fragments: Vec::new(),
            id: Uuid::new_v4().to_string(),
            speaker: transcript::Speaker::User,
            text: "Check the calendar".into(),
            start_ms: 0,
            end_ms: 1000,
            sealed: true,
            complete: true,
        };
        transcript::persist(&state.db, &call, &segment)
            .await
            .unwrap();
        let request = transcript::delegate(&state.db, &call, "permission-root", &segment)
            .await
            .unwrap();
        assert!(request.execution_enrolled);
        let request = voice::ensure_task_conversation(&state.db, &state.encryption_keys, &request)
            .await
            .unwrap();
        let hidden = request.task_conversation_id.as_deref().unwrap();
        let mut start = engine::TurnStart::from(&turn(Some(hidden), &segment.text));
        start.execution_enrollment = true;
        let row = Box::pin(engine::begin_turn_with_voice(
            &state.db,
            &visible.user_id,
            start.clone(),
            &state.encryption_keys,
            Some(&request.id),
        ))
        .await
        .unwrap();
        let task = row
            .active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .as_ref()
            .unwrap()
            .clone();
        assert_eq!(task.task.root_id, request.message_id);
        assert!(row.automation_thread);
        let key = crate::services::key_service::get_api_key(
            &state.db,
            &visible.user_id,
            &row.credential_api_key_id,
        )
        .await
        .unwrap();
        let auth = crate::mw::auth::api_key_auth_user(&state.db, &key, None, None, None)
            .await
            .unwrap();
        assert!(auth.execution_permission.is_some());
        let chat = auth.assistant_chat.as_ref().unwrap();
        assert!(chat.execution_voice_task);
        assert!(!chat.execution_unsupported);
        assert!(!crate::services::execution_permission_dispatch::proposals::supported_chat(chat));
        voice::cancel(&state.db, &visible.user_id, &visible.id, &request.id)
            .await
            .unwrap();
        let root = state
            .db
            .collection::<bson::Document>("assistant_messages")
            .find_one(doc! {"_id":&task.task.root_id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            root.get_document("execution_task")
                .unwrap()
                .get_bool("cancelled")
                .unwrap()
        );
        let mut session = state.db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        assert!(
            crate::services::execution_permission_dispatch::tasks::fence(
                &state.db,
                &mut session,
                &task,
            )
            .await
            .is_err()
        );
        session.abort_transaction().await.unwrap();
        let stopped = state
            .db
            .collection::<crate::models::assistant_conversation::AssistantConversation>(
                "assistant_conversations",
            )
            .find_one(doc! {"_id":hidden})
            .await
            .unwrap()
            .unwrap();
        assert!(stopped.active_turn.as_ref().unwrap().stop_requested);
        assert!(
            crate::services::assistant_access_policy::require_same_live_turn(chat, &stopped)
                .is_err()
        );
        state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn voice_backend_task_refuses_only_outstanding_manual_approval() {
    use crate::models::{
        assistant_settings::AccessMode,
        service_approval_config::{ApprovalEffect, ApprovalMode},
    };
    use crate::services::{approval_service, assistant_settings_service as settings};
    use crate::services::{assistant_voice as voice, execution_permission_dispatch::phase_b_tests};
    use axum::{
        Extension, Router,
        body::Body,
        http::{Request, StatusCode},
        routing::any,
    };
    use tower::ServiceExt;
    let (state, visible, mut call) = setup("proposal_voice_v2").await;
    phase_b_tests::enroll(&state.db, &visible.user_id).await;
    call.execution_enrolled = true;
    let segment = transcript::Segment {
        interrupted: false,
        fragments: Vec::new(),
        id: Uuid::new_v4().to_string(),
        speaker: transcript::Speaker::User,
        text: "Check status".into(),
        start_ms: 0,
        end_ms: 1000,
        sealed: true,
        complete: true,
    };
    transcript::persist(&state.db, &call, &segment)
        .await
        .unwrap();
    let request = transcript::delegate(&state.db, &call, "v2-status", &segment)
        .await
        .unwrap();
    let request = voice::ensure_task_conversation(&state.db, &state.encryption_keys, &request)
        .await
        .unwrap();
    let hidden = request.task_conversation_id.as_deref().unwrap();
    let mut start = engine::TurnStart::from(&turn(Some(hidden), &segment.text));
    start.execution_enrollment = true;
    let row = Box::pin(engine::begin_turn_with_voice(
        &state.db,
        &visible.user_id,
        start,
        &state.encryption_keys,
        Some(&request.id),
    ))
    .await
    .unwrap();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/status"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok":true})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let mut service = test_auto_connected_catalog_service();
    service.base_url = server.uri();
    service.slug = "voice-v2-status".into();
    state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&service)
        .await
        .unwrap();
    let endpoint = Uuid::new_v4().to_string();
    let connection = Uuid::new_v4().to_string();
    state
        .db
        .collection("user_endpoints")
        .insert_one(test_user_endpoint(
            &endpoint,
            &visible.user_id,
            "Status",
            &server.uri(),
            None,
            None,
        ))
        .await
        .unwrap();
    state
        .db
        .collection("user_services")
        .insert_one(test_user_service(
            &connection,
            &visible.user_id,
            "voice-v2-status",
            &endpoint,
            Some(&service.id),
            None,
        ))
        .await
        .unwrap();
    let policy = |required, effect| {
        approval_service::set_service_approval_config(
            &state.db,
            &visible.user_id,
            &service.id,
            "Status",
            Some(required),
            Some(&ApprovalMode::PerRequest),
            None,
            effect,
        )
    };
    policy(true, None).await.unwrap();
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &state.db,
        &state.encryption_keys,
        &visible.user_id,
        &row.id,
    )
    .await
    .unwrap()
    .unwrap();
    let app = Router::new()
        .route(
            "/proxy/s/{slug}/{*path}",
            any(crate::handlers::proxy::proxy_request_by_slug).layer(Extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy,
                ),
            )),
        )
        .with_state(state.clone());
    let read_status = || async {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/proxy/s/voice-v2-status/status")
                    .header("x-api-key", credential.raw_key.as_str())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        )
    };
    let (status, body) = read_status().await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "approval_unsupported", "{body}");
    assert_eq!(body["error_code"], 12502, "{body}");
    for collection in ["approval_requests", "assistant_acknowledgements"] {
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0,
            "{collection}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    let set_mode = |mode| {
        settings::update(
            &state.db,
            &visible.user_id,
            settings::Update {
                access_mode: Some(mode),
                ..Default::default()
            },
        )
    };
    set_mode(AccessMode::Autopilot).await.unwrap();
    let (status, body) = read_status().await;
    assert_eq!(
        status,
        StatusCode::OK,
        "Full access with a personal approval policy: {body}"
    );
    assert_eq!(body["ok"], true);

    policy(true, Some(&ApprovalEffect::Deny)).await.unwrap();
    let (status, body) = read_status().await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "forbidden", "{body}");

    set_mode(AccessMode::Nyxmode).await.unwrap();
    policy(false, Some(&ApprovalEffect::AutoAllow))
        .await
        .unwrap();
    let (status, body) = read_status().await;
    assert_eq!(status, StatusCode::OK, "No approval required: {body}");
    assert_eq!(body["ok"], true);
    for collection in ["approval_requests", "assistant_acknowledgements"] {
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(collection)
                .count_documents(doc! {"status":"pending"})
                .await
                .unwrap(),
            0,
            "{collection}"
        );
    }
    server.verify().await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn task_links_publish_once_after_hangup_and_carry_durable_speech_facts() {
    Box::pin(async {
        use crate::models::assistant_conversation::COLLECTION_NAME as THREADS;
        use crate::models::assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES};
        use crate::services::assistant_voice as voice;

        let (state, visible, call) = setup("voice_task_link_facts").await;
        let db = &state.db;
        db.collection::<bson::Document>(THREADS)
            .update_one(
                doc! {"_id": &visible.id},
                doc! {"$set": {"reply_channel": {
                    "nyxbot_channel_id": Uuid::new_v4().to_string(),
                    "partition": "owner-private-chat", "platform": "telegram"
                }}},
            )
            .await
            .unwrap();
        let request = voice::enqueue(
            db,
            &call.user_id,
            &visible.id,
            &call.id,
            "link-task",
            "Create a channel link",
        )
        .await
        .unwrap();
        let request = voice::ensure_task_conversation(db, &state.encryption_keys, &request)
            .await
            .unwrap();
        let hidden = Box::pin(engine::begin_turn_with_voice(
            db,
            &call.user_id,
            &turn(
                request.task_conversation_id.as_deref(),
                "Create a channel link",
            ),
            &state.encryption_keys,
            Some(&request.id),
        ))
        .await
        .unwrap();
        session::close(db, &call, "user_ended", true).await.unwrap();
        let publication = links::Publication {
            user_id: call.user_id.clone(),
            parent_id: visible.id.clone(),
            conversation_id: hidden.id.clone(),
            turn_id: hidden.active_turn.as_ref().unwrap().turn_id.clone(),
        };
        let url = format!("{}/connect/bot/nyx_bcl_task", state.config.frontend_url);
        let raw = serde_json::json!({"content": [{"type": "text", "text": &url}]});
        for _ in 0..2 {
            let output = links::present(&state, &publication, "tool-1", raw.clone()).await;
            assert_eq!(output["links_in_chat"], 1);
            let context = output.to_string();
            assert!(!context.contains("nyx_bcl_") && !context.contains("nyx_clk_"));
            assert!(!context.contains("://"));
        }
        Box::pin(engine::finish_turn(
            db,
            &hidden,
            &hidden.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "The link is in the chat.".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        ))
        .await
        .unwrap();
        let request = voice::get(db, &call.user_id, &visible.id, &request.id)
            .await
            .unwrap();
        let source = voice::result_message(db, &request).await.unwrap().unwrap();
        assert!(!source.text.contains("nyx_bcl_") && !source.text.contains("nyx_clk_"));
        assert!(!source.text.contains("://"));
        let id = voice::publish_result(&state, &request, &source)
            .await
            .unwrap()
            .unwrap();
        let messages = db.collection::<AssistantMessage>(MESSAGES);
        let copied = messages.find_one(doc! {"_id": &id}).await.unwrap().unwrap();
        assert!(!copied.text.contains("nyx_bcl_") && !copied.text.contains("nyx_clk_"));
        assert!(!copied.text.contains("://"));
        assert_eq!(
            copied.turn_metadata.as_ref().unwrap().links_in_chat,
            Some(1)
        );
        let publication = messages
            .find_one(doc! {
                "conversation_id": &visible.id,
                "turn_metadata.voice_link_publication": {"$exists": true}
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(publication.text, format!("<{url}>"));
        assert_eq!(
            messages
                .count_documents(doc! {
                    "conversation_id": &visible.id,
                    "turn_metadata.voice_link_publication": {"$exists": true}
                })
                .await
                .unwrap(),
            1
        );
        for collection in [
            "channel_text_deliveries",
            "channel_reply_deliveries",
            "channel_messages",
            "nyxbot_gateway_responses",
            "nyxbot_events",
        ] {
            assert_eq!(
                db.collection::<bson::Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
                "No channel send/outbox: {collection}"
            );
        }
        state.db.drop().await.unwrap();
    })
    .await;
}

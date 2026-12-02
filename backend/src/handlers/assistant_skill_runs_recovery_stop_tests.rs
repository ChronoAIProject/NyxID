//! Skill Stop must cancel recovery responses without a subscriber and keep
//! chat Stop's machine cleanup while the exact turn still holds its fence.
use super::*;
use crate::services::{
    assistant_agent_credential_service as credentials, assistant_nyxagent_runtime as runtime,
    assistant_turn_observability as observability,
};
use axum::{http::StatusCode, routing::get};

#[derive(Clone, Default)]
struct CancelRequests(Arc<Mutex<Vec<(String, String, String)>>>);

const RECOVERY_SESSION: &str = "conv_0123456789abcdef0123456789abcdef";
const RECOVERY_RESPONSE: &str =
    "resp_0123456789abcdef0123456789abcdef_abcdef0123456789abcdef0123456789";

fn upstream(calls: CancelRequests, confirmed: bool) -> Router {
    let cancel = post(move |uri: axum::http::Uri, headers: HeaderMap| {
        let calls = calls.clone();
        async move {
            calls.0.lock().await.push((
                uri.path().into(),
                headers["idempotency-key"].to_str().unwrap().into(),
                headers["authorization"].to_str().unwrap().into(),
            ));
            if !confirmed {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if uri.path() == "/v1/responses/cancel" {
                // Cancellation before response.created confirms absence.
                Json(
                    json!({"status":"cancelled","response":null,"response_id":null,
                    "conversation_id":null,"last_sequence_number":null}),
                )
                .into_response()
            } else {
                Json(
                    json!({"status":"cancelled","conversation_id":RECOVERY_SESSION,
                    "response_id":RECOVERY_RESPONSE,"last_sequence_number":2,
                    "response":{"id":RECOVERY_RESPONSE,"conversation":{"id":RECOVERY_SESSION},
                        "status":"cancelled","output":[],"error":{"code":"cancelled"}}}),
                )
                .into_response()
            }
        }
    });
    Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({"data":[{"id":engine::DEFAULT_MODEL,"inference_credential":"thread"}]}))
            }),
        )
        .route(
            "/v1/capabilities",
            get(|| async {
                Json(json!({"reattach": {
                    "protocol":"nyxagent-reattach-v1",
                    "credential_watch":{"interval_seconds":30,"model_request_max_age_seconds":15},
                    "max_events":64,"recent_events":32,"max_event_bytes":65536,
                    "absence_retention_seconds":604800,"retention_seconds":3600,
                    "max_subscribers_per_response":8,"max_subscribers_per_owner":32
                }}))
            }),
        )
        .route("/v1/responses/cancel", cancel.clone())
        .route(&format!("/v1/responses/{RECOVERY_RESPONSE}/cancel"), cancel)
}

struct Bound {
    row: AssistantConversation,
    run: String,
    earlier_job: String,
    window: String,
}

/// Seed turns, machine jobs, readiness, metadata and recovery through their
/// production writers. No run/subscriber worker is started.
async fn bound(h: &Harness, recovery: bool) -> Bound {
    let row = live_thread(h).await;
    let earlier_job = job(h, &row, &turn_of(&row)).await;
    attach_skill(h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(h, &row.id).await;
    settle(h, &row.id).await;
    if recovery {
        crate::services::security_readiness_service::ready_turn_restart_test_replica(&h.state.db)
            .await;
        set_platform_override(
            &h.state.db,
            crate::services::feature_flag_service::TURN_HANDOFF_FLAG_KEY,
            &FlagTarget::User(OWNER.into()),
            true,
            OWNER,
        )
        .await
        .unwrap();
        engine::require_enabled_features(&h.state.db, OWNER)
            .await
            .unwrap();
        let auth = test_auth_user(OWNER);
        assert!(
            crate::handlers::assistant_nyxagent::live_models(
                &h.state,
                &auth,
                Some(crate::handlers::assistant_nyxagent::SERVER_TURN_POLICY),
            )
            .await
            .is_some()
        );
        let credential = credentials::load_for_conversation(
            &h.state.db,
            &h.state.encryption_keys,
            OWNER,
            &row.id,
        )
        .await
        .unwrap()
        .unwrap();
        let transport = crate::handlers::assistant_nyxagent::http_egress(h.state.clone(), auth);
        runtime::upstream_capabilities(
            &h.state,
            transport.as_ref(),
            &runtime::owner_context(&row).unwrap(),
            &credential,
            Some(crate::handlers::assistant_nyxagent::SERVER_TURN_POLICY),
        )
        .await;
        assert!(runtime::cached_reattach(&h.state.db).is_some());
    }
    let mut start = engine::TurnStart::from(&engine::TurnRequest {
        conversation_id: Some(row.id.clone()),
        text: "start research-to-github-issue".into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    });
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    let metadata = if recovery {
        Some(
            crate::handlers::assistant_nyxagent::restart_metadata(
                &h.state,
                &test_auth_user(OWNER),
                Some(crate::handlers::assistant_nyxagent::SERVER_TURN_POLICY),
            )
            .await,
        )
    } else {
        None
    };
    let row = engine::claim_turn(
        &h.state.db,
        OWNER,
        start,
        &h.state.encryption_keys,
        None,
        metadata,
    )
    .await
    .unwrap()
    .conversation;
    assert_eq!(
        row.active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .is_some(),
        recovery
    );
    let (started, refused) = tool(
        &h.state,
        &chat(h, &row.id).await,
        "start_skill",
        &json!({"card_id":card}),
    )
    .await
    .unwrap();
    assert!(!refused, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    let window = format!("skill-stop-{}", uuid::Uuid::new_v4());
    if recovery {
        observability::attempt(
            &h.state.db,
            &row,
            &window,
            chrono::Utc::now() + chrono::Duration::seconds(30),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    }
    let row = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    Bound {
        row,
        run,
        earlier_job,
        window,
    }
}

async fn cancelled(h: &Harness, row: &AssistantConversation, outcome: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if h.state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .find_one(doc! {"event_type":"assistant_background_cancel", "event_data.conversation_id":&row.id,
                    "event_data.turn_id":turn_of(row), "event_data.outcome":outcome}).await.unwrap().is_some()
            { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("bounded background cancellation completed");
}

#[tokio::test]
async fn recovery_skill_stop_cancels_the_captured_window_without_a_subscriber() {
    for (known_response, confirmed) in [(false, true), (false, false), (true, true), (true, false)]
    {
        let calls = CancelRequests::default();
        let h = setup_with_upstream(
            "skill_runs_recovery_stop",
            crate::models::assistant_settings::AccessMode::Nyxmode,
            upstream(calls.clone(), confirmed),
        )
        .await;
        let mut bound = bound(&h, true).await;
        if known_response {
            assert!(
                crate::services::assistant_steering::set_running_response(
                    &h.state.db,
                    &bound.row,
                    Some(&crate::models::assistant_conversation::RunningResponse {
                        credential_api_key_id: bound.row.credential_api_key_id.clone(),
                        response_id: RECOVERY_RESPONSE.into(),
                        session_id: RECOVERY_SESSION.into(),
                    }),
                )
                .await
                .unwrap()
            );
            bound.row = engine::get(&h.state.db, OWNER, &bound.row.id)
                .await
                .unwrap();
        }
        let credential = credentials::load_for_conversation(
            &h.state.db,
            &h.state.encryption_keys,
            OWNER,
            &bound.row.id,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            press_stop(&h, &bound.row, &bound.run).await["outcome"],
            "stopped"
        );
        let stopped = engine::get(&h.state.db, OWNER, &bound.row.id)
            .await
            .unwrap();
        assert!(
            stopped.active_turn.is_none(),
            "recovery Stop settles synchronously"
        );
        assert_eq!(
            run_of(&h, &bound.row.id, &bound.run).await.state,
            RunState::Cancelled
        );
        cancelled(
            &h,
            &bound.row,
            if confirmed {
                "cancelled"
            } else {
                "cancel_unconfirmed"
            },
        )
        .await;
        let requests = calls.0.lock().await;
        assert!(!requests.is_empty());
        let expected_path = if known_response {
            format!("/v1/responses/{RECOVERY_RESPONSE}/cancel")
        } else {
            "/v1/responses/cancel".into()
        };
        for (path, key, authorization) in requests.iter() {
            assert_eq!(path, &expected_path, "known response: {known_response}");
            assert_eq!(key, &bound.window);
            assert!(
                authorization == &format!("Bearer {}", credential.raw_key.as_str()),
                "cancellation uses the captured turn's credential"
            );
        }
        if confirmed {
            assert_eq!(requests.len(), 1);
        }
        drop(requests);
        let stopped = engine::get(&h.state.db, OWNER, &bound.row.id)
            .await
            .unwrap();
        assert_eq!(stopped.stopped_window.is_some(), !confirmed);
        assert_eq!(
            press_stop(&h, &bound.row, &bound.run).await["outcome"],
            "already_ended"
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn recovery_skill_stop_cancels_earlier_background_machine_job_before_settlement() {
    let calls = CancelRequests::default();
    let h = setup_with_upstream(
        "skill_runs_recovery_machine",
        crate::models::assistant_settings::AccessMode::Nyxmode,
        upstream(calls, true),
    )
    .await;
    let bound = bound(&h, true).await;
    assert_eq!(state_of(&h, JOBS, &bound.earlier_job).await, "running");
    let current_job = job(&h, &bound.row, &turn_of(&bound.row)).await;
    let watch_id = watch(&h, &bound.row, &turn_of(&bound.row)).await;
    let node = machine_node(&h, &bound.row).await;
    let (peer, mut requests) = crate::services::machine_integration_tests::peer(
        &machine_fixture(&h, &bound.row).await,
        &node,
        json!({"ok":true}),
    )
    .await;
    assert_eq!(
        press_stop(&h, &bound.row, &bound.run).await["outcome"],
        "stopped"
    );
    let request = tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.operation, nyxid_machine::Operation::Cancel);
    assert_eq!(request.parameters["conversation_id"], bound.row.id);
    assert_eq!(request.parameters["turn_id"], turn_of(&bound.row));
    assert_eq!(state_of(&h, JOBS, &bound.earlier_job).await, "finished");
    assert_eq!(state_of(&h, JOBS, &current_job).await, "finished");
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelled");
    assert!(
        engine::get(&h.state.db, OWNER, &bound.row.id)
            .await
            .unwrap()
            .active_turn
            .is_none()
    );
    cancelled(&h, &bound.row, "cancelled").await;
    peer.abort();
    h.finish().await;
}

#[tokio::test]
async fn recovery_skill_stop_cleanup_never_targets_a_replacement_turn() {
    let calls = CancelRequests::default();
    let h = setup_with_upstream(
        "skill_runs_recovery_replaced",
        crate::models::assistant_settings::AccessMode::Nyxmode,
        upstream(calls.clone(), true),
    )
    .await;
    let bound = bound(&h, true).await;
    let old_job = job(&h, &bound.row, &turn_of(&bound.row)).await;
    let replacement = Mutex::new(None);
    resume_after(
        "skill_run_stop_committed",
        stop_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            Path((bound.row.id.clone(), bound.run.clone())),
        ),
        async {
            engine::stop_exact_turn(&h.state.db, OWNER, &bound.row.id, &turn_of(&bound.row))
                .await
                .unwrap();
            let next = super::super::version::owner_turn(&h, &bound.row.id, false).await;
            let next_job = job(&h, &next, &turn_of(&next)).await;
            *replacement.lock().await = Some((next, next_job));
        },
    )
    .await;
    let (next, next_job) = replacement.into_inner().unwrap();
    let current = engine::get(&h.state.db, OWNER, &bound.row.id)
        .await
        .unwrap();
    assert_eq!(turn_of(&current), turn_of(&next));
    assert!(!current.active_turn.unwrap().stop_requested);
    assert_eq!(state_of(&h, JOBS, &next_job).await, "running");
    assert_eq!(state_of(&h, JOBS, &old_job).await, "finished");
    assert_eq!(state_of(&h, JOBS, &bound.earlier_job).await, "running");
    assert!(calls.0.lock().await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn ordinary_skill_stop_keeps_foreground_cleanup_without_background_cancel() {
    let calls = CancelRequests::default();
    let h = setup_with_upstream(
        "skill_runs_foreground_stop",
        crate::models::assistant_settings::AccessMode::Nyxmode,
        upstream(calls.clone(), true),
    )
    .await;
    let bound = bound(&h, false).await;
    let watch_id = watch(&h, &bound.row, &turn_of(&bound.row)).await;
    assert_eq!(
        press_stop(&h, &bound.row, &bound.run).await["outcome"],
        "stopped"
    );
    let current = engine::get(&h.state.db, OWNER, &bound.row.id)
        .await
        .unwrap();
    assert_eq!(turn_of(&current), turn_of(&bound.row));
    assert!(current.active_turn.unwrap().stop_requested);
    assert_eq!(state_of(&h, JOBS, &bound.earlier_job).await, "finished");
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelled");
    assert!(calls.0.lock().await.is_empty());
    settle(&h, &bound.row.id).await;
    h.finish().await;
}

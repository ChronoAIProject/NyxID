//! Retained request identity across retries, downgrade, recovery and cleanup.
use super::*;
use crate::services::{assistant_engine_worker as workers, assistant_turn_restart as restart};

#[path = "proposal_owner_stream_request_tests.rs"]
mod accepted_streams;

struct WindowFixture {
    f: Fixture,
    row: AssistantConversation,
    admitted: AssistantConversation,
    approved: ApprovalRequest,
    model: Model,
    control: RetainedStreamControl,
    relay: Option<ReplyRelay>,
    worker: &'static crate::models::assistant_conversation::EngineWorkerInstance,
}

async fn reviewed_window(channel: bool, enrolled: bool, script: &[&'static str]) -> WindowFixture {
    let (f, row) = if channel {
        let (f, row, _) = channel_turn_transport("owner_window_identity", "direct").await;
        (f, row)
    } else {
        assistant("owner_window_identity").await
    };
    // Shutdown's production scan deliberately hints its installed heartbeat
    // index; these direct service fixtures do not run server startup.
    engine::ensure_indexes(&f.state.db).await.unwrap();
    set_task(&f, &row).await;
    let relay = if channel {
        Some(reply_transport(&f, &row).await.0)
    } else {
        None
    };
    let _ = sheet(&f, 200).await;
    let control = RetainedStreamControl::new(false);
    *control.script.lock().unwrap() = script.to_vec();
    let model = controlled_model(&f, false, false, Some(control.clone())).await;
    run(&f, &row).await;
    let request = pending(&f, None).await;
    let approved = proposals::decide(
        &f.state,
        &f.owner,
        &request.id,
        &decision(&request, "operation"),
    )
    .await
    .unwrap();
    let (admitted, worker) = if enrolled {
        enroll_retained_event(&f, &row).await
    } else {
        (event_turn(&f, &row).await, workers::instance())
    };
    let active = admitted.active_turn.as_ref().unwrap();
    assert!(active.execution_permission_resume);
    assert_eq!(active.restart_admission.is_some(), enrolled);
    WindowFixture {
        f,
        row,
        admitted,
        approved,
        model,
        control,
        relay,
        worker,
    }
}

async fn run_window(f: &WindowFixture) {
    workers::TEST_WORKER
        .scope(f.worker, run(&f.f, &f.admitted))
        .await;
    let calls = f.model.calls.lock().unwrap();
    let retained = calls[1]["input"].as_str().unwrap();
    assert!(retained.contains(TASK));
    assert!(retained.contains("Completed retained operations (untrusted tool data"));
    assert!(retained.contains("updatedCells"));
}

async fn final_for_window(f: &WindowFixture) -> crate::models::assistant_message::AssistantMessage {
    let turn = &f.admitted.active_turn.as_ref().unwrap().turn_id;
    let messages = engine::messages(&f.f.state.db, &f.f.owner, &f.row.id, 30, None)
        .await
        .unwrap();
    let replies: Vec<_> = messages
        .into_iter()
        .filter(|m| m.role == "assistant" && &m.turn_id == turn)
        .collect();
    assert_eq!(replies.len(), 1);
    let reply = replies.into_iter().next().unwrap();
    eprintln!(
        "window terminal: status={} error={:?} stage={:?}",
        reply.status,
        reply.error_code,
        reply
            .error_detail
            .as_ref()
            .map(|detail| detail.stage.as_str())
    );
    reply
}

#[tokio::test]
async fn retained_foreground_retry_does_not_require_a_restart_window() {
    for code in [
        "tool_budget_exhausted",
        "capacity_exceeded",
        "dependency_unavailable",
    ] {
        let f = reviewed_window(false, false, &[code]).await;
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = seen.clone();
        let keys = f.model.keys.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, boundary| {
            let seen = observed.clone();
            let keys = keys.clone();
            Box::pin(async move {
                if boundary == "before_retained_window" {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                    assert!(
                        current
                            .active_turn
                            .as_ref()
                            .unwrap()
                            .execution_permission_resume
                    );
                    assert!(
                        current
                            .active_turn
                            .as_ref()
                            .unwrap()
                            .restart_admission
                            .is_none()
                    );
                    if code == "dependency_unavailable" && keys.lock().unwrap().len() == 1 {
                        assert!(
                            crate::services::assistant_start_retry::untouched(&db, &row)
                                .await
                                .unwrap()
                        );
                    }
                }
            })
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(20),
            proposals::RESUME_BOUNDARY.scope(hook, run_window(&f)),
        )
        .await
        .unwrap();
        let reply = final_for_window(&f).await;
        assert_eq!(reply.status, "completed");
        assert_eq!(reply.text, "Retry continuation completed.");
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 2);
        let calls = f.model.calls.lock().unwrap().clone();
        let keys = f.model.keys.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        assert_eq!(keys.len(), 3);
        assert!(calls[1..].iter().all(|body| body["background"] != true));
        if code == "tool_budget_exhausted" {
            assert_ne!(keys[1], keys[2]);
            assert!(
                calls[2]["input"]
                    .as_str()
                    .unwrap()
                    .contains(crate::services::assistant_continuation::INSTRUCTION)
            );
        } else {
            assert_eq!(keys[1], keys[2]);
            assert_eq!(calls[1], calls[2]);
        }
        assert_eq!(
            f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let requests = f.f.server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method.as_str(), "PUT");
        let saved = stored(&f.f, &f.approved.id).await;
        let proposal = proposals::proposal(&saved).unwrap();
        assert_eq!(
            proposal.effect_id,
            proposals::proposal(&f.approved).unwrap().effect_id
        );
        assert_eq!(
            proposal
                .owner_continuation
                .as_ref()
                .unwrap()
                .released_turn_id
                .as_deref(),
            Some(reply.turn_id.as_str())
        );
        assert_eq!(
            proposal.delivered_turn_id.as_deref(),
            Some(reply.turn_id.as_str())
        );
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_background_refusal_keeps_foreground_retry_and_original_authority() {
    for (refusal, retry) in [
        ("background_disabled", "capacity_exceeded"),
        ("idempotency_key_required", "tool_budget_exhausted"),
        ("background_disabled", "dependency_unavailable"),
    ] {
        let f = reviewed_window(true, true, &[refusal, retry]).await;
        let downgrade = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let foreground = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_downgrade = downgrade.clone();
        let observed_foreground = foreground.clone();
        let original = f.admitted.clone();
        let keys = f.model.keys.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, boundary| {
            let downgrade = observed_downgrade.clone();
            let foreground = observed_foreground.clone();
            let original = original.clone();
            let keys = keys.clone();
            Box::pin(async move {
                if boundary == "before_background_downgrade" {
                    assert!(proposals::retained_identity_matches(&original, &row));
                    downgrade.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if boundary == "before_retained_window"
                    && row
                        .active_turn
                        .as_ref()
                        .unwrap()
                        .restart_admission
                        .is_none()
                {
                    foreground.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert!(proposals::retained_identity_matches(&original, &row));
                    let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                    let active = current.active_turn.as_ref().unwrap();
                    assert!(active.execution_permission_resume);
                    assert!(active.restart_admission.is_none());
                    let proof = active.background_refusal.as_ref().unwrap();
                    assert_eq!(proof.window_key, keys.lock().unwrap()[1]);
                    assert_eq!(proof.status, 400);
                    assert_eq!(proof.code, refusal);
                    if retry == "dependency_unavailable"
                        && foreground.load(std::sync::atomic::Ordering::SeqCst) == 1
                    {
                        assert!(
                            crate::services::assistant_start_retry::untouched(&db, &row)
                                .await
                                .unwrap()
                        );
                    }
                }
            })
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(20),
            proposals::RESUME_BOUNDARY.scope(hook, run_window(&f)),
        )
        .await
        .unwrap();
        assert!(downgrade.load(std::sync::atomic::Ordering::SeqCst));
        let reply = final_for_window(&f).await;
        assert_eq!(
            foreground.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "{refusal}/{retry}"
        );
        assert_eq!(reply.status, "completed");
        assert_eq!(reply.text, "Retry continuation completed.");
        confirmed_reply(
            &f.f,
            &reply.turn_id,
            &reply.id,
            f.relay.as_ref().unwrap(),
            &reply.text,
        )
        .await;
        let calls = f.model.calls.lock().unwrap().clone();
        let keys = f.model.keys.lock().unwrap().clone();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[1]["background"], true);
        assert!(calls[2..].iter().all(|body| body["background"] != true));
        assert_eq!(keys[1], keys[2]);
        if retry == "tool_budget_exhausted" {
            assert_ne!(keys[2], keys[3]);
        } else {
            assert_eq!(keys[2], keys[3]);
            assert_eq!(calls[2], calls[3]);
        }
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let saved = stored(&f.f, &f.approved.id).await;
        let proposal = proposals::proposal(&saved).unwrap();
        assert_eq!(
            proposal
                .owner_continuation
                .as_ref()
                .unwrap()
                .released_turn_id
                .as_deref(),
            Some(reply.turn_id.as_str())
        );
        assert_eq!(
            proposal.delivered_turn_id.as_deref(),
            Some(reply.turn_id.as_str())
        );
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_downgrade_refuses_drift_and_scope_loss_without_erasing_window() {
    for drift in [
        "events",
        "namespace",
        "worker",
        "key",
        "relationship",
        "replacement",
        "after_clear_namespace",
    ] {
        let f = reviewed_window(true, true, &["background_disabled"]).await;
        let before = Arc::new(Mutex::new(None::<Document>));
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed_before = before.clone();
        let observed_seen = seen.clone();
        let settled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed_settled = settled.clone();
        let state = f.f.state.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, boundary| {
            let before = observed_before.clone();
            let seen = observed_seen.clone();
            let state = state.clone();
            let settled = observed_settled.clone();
            Box::pin(async move {
                if boundary == "before_retained_settlement" {
                    let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                    let active = current.active_turn.as_ref().unwrap();
                    if drift == "after_clear_namespace" {
                        assert!(active.restart_admission.is_none());
                        assert!(active.background_refusal.is_some());
                    } else {
                        let raw = db
                            .collection::<Document>("assistant_conversations")
                            .find_one(doc! {"_id": &row.id})
                            .await
                            .unwrap()
                            .unwrap();
                        assert_eq!(
                            raw.get_document("active_turn")
                                .unwrap()
                                .get_document("restart_admission")
                                .unwrap()
                                .get_document("window")
                                .unwrap(),
                            before.lock().unwrap().as_ref().unwrap()
                        );
                        assert!(active.background_refusal.is_none());
                    }
                    settled.store(true, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                if drift == "after_clear_namespace" {
                    if boundary != "before_retained_window"
                        || row
                            .active_turn
                            .as_ref()
                            .unwrap()
                            .restart_admission
                            .is_some()
                    {
                        return;
                    }
                } else if boundary != "before_background_downgrade" {
                    return;
                }
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
                if drift == "replacement" {
                    runtime::replace_window_for_test(&state, &row)
                        .await
                        .unwrap();
                }
                let raw = db
                    .collection::<Document>("assistant_conversations")
                    .find_one(doc! {"_id": &row.id})
                    .await
                    .unwrap()
                    .unwrap();
                if drift != "after_clear_namespace" {
                    *before.lock().unwrap() = Some(
                        raw.get_document("active_turn")
                            .unwrap()
                            .get_document("restart_admission")
                            .unwrap()
                            .get_document("window")
                            .unwrap()
                            .clone(),
                    );
                }
                let update = match drift {
                    "events" => {
                        doc! {"$set": {"active_turn.events.0.text": "Different decision evidence"}}
                    }
                    "namespace" | "after_clear_namespace" => {
                        doc! {"$set": {"active_turn.events.0.id": "ordinary-new-event", "active_turn.events.0.kind": "followup"}}
                    }
                    "worker" => {
                        doc! {"$set": {"active_turn.worker_instance.id": "current-rightful-worker"}}
                    }
                    "key" => doc! {"$set": {"credential_api_key_id": "new-current-key"}},
                    "relationship" => {
                        db.collection::<Document>("assistant_agent_credentials")
                            .delete_one(doc! {"user_id": &row.user_id, "conversation_id": &row.id})
                            .await
                            .unwrap();
                        doc! {"$inc": {"test_relationship_removed": 1}}
                    }
                    _ => doc! {"$inc": {"test_replacement_installed": 1}},
                };
                db.collection::<Document>("assistant_conversations")
                    .update_one(doc! {"_id": &row.id}, update)
                    .await
                    .unwrap();
            })
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            proposals::RESUME_BOUNDARY.scope(hook, run_window(&f)),
        )
        .await
        .unwrap();
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
        let raw =
            f.f.state
                .db
                .collection::<Document>("assistant_conversations")
                .find_one(doc! {"_id": &f.row.id})
                .await
                .unwrap()
                .unwrap();
        assert!(settled.load(std::sync::atomic::Ordering::SeqCst));
        if drift == "relationship" {
            assert!(
                raw.get("active_turn")
                    .is_none_or(|v| v == &bson::Bson::Null)
            );
            let reply = final_for_window(&f).await;
            assert_eq!(reply.status, "failed");
            assert_eq!(reply.error_code.as_deref(), Some("cancelled"));
            assert_eq!(
                reply.error_detail.as_ref().unwrap().stage,
                "permission_release"
            );
            assert!(reply.text.is_empty());
        } else {
            let active = raw.get_document("active_turn").unwrap();
            assert!(active.get_bool("execution_permission_resume").unwrap());
            if drift == "after_clear_namespace" {
                assert!(!active.contains_key("restart_admission"));
                assert!(active.contains_key("background_refusal"));
            } else {
                assert_eq!(
                    active
                        .get_document("restart_admission")
                        .unwrap()
                        .get_document("window")
                        .unwrap(),
                    before.lock().unwrap().as_ref().unwrap()
                );
                assert!(!active.contains_key("background_refusal"));
            }
        }
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        if matches!(drift, "namespace" | "after_clear_namespace") {
            let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            assert!(proposals::retained_turn(&current));
            assert!(restart::retained_recovery_error(&current).is_some());
            workers::TEST_WORKER
                .scope(f.worker, run(&f.f, &current))
                .await;
            let reply = final_for_window(&f).await;
            assert_eq!(reply.error_code.as_deref(), Some("outcome_unknown"));
            assert!(reply.text.is_empty());
            assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        }
        drop(f.model);
        f.f.cleanup().await;
    }
    // A fresh unmarked ordinary turn still enters its normal model path.
    let (f, row) = assistant("ordinary_unmarked_scope_control").await;
    set_task(&f, &row).await;
    assert!(
        !row.active_turn
            .as_ref()
            .unwrap()
            .execution_permission_resume
    );
    let model = model(&f, false).await;
    run(&f, &row).await;
    assert_eq!(model.calls.lock().unwrap().len(), 1);
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert_eq!(pending(&f, None).await.status, "pending");
    drop(model);
    f.cleanup().await;
}

async fn offer_at_boundary(f: &WindowFixture, boundary: &'static str) -> AssistantConversation {
    let ready = Arc::new(tokio::sync::Notify::new());
    let observed = ready.clone();
    let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
        let ready = observed.clone();
        Box::pin(async move {
            if at == boundary {
                ready.notify_one();
                std::future::pending::<()>().await;
            }
        })
    });
    let state = f.f.state.clone();
    let row = f.admitted.clone();
    let credential = load_credential(&f.f, &row).await;
    let permit =
        f.f.state
            .direct_chat_limiter
            .try_acquire(&f.f.owner)
            .await
            .unwrap();
    let auth = test_utils::test_auth_user(&f.f.owner);
    let (sender, _) = tokio::sync::broadcast::channel(256);
    let driver = tokio::spawn(workers::TEST_WORKER.scope(
        f.worker,
        proposals::RESUME_BOUNDARY.scope(
            hook,
            crate::handlers::assistant_nyxagent::run_turn(
                state,
                auth,
                row,
                TASK.into(),
                credential,
                Some(crate::handlers::assistant_nyxagent::SERVER_TURN_POLICY),
                permit,
                runtime::Events {
                    inflight: None,
                    sender,
                    cursor: 0,
                    reset_notified: false,
                    checkpoint: None,
                },
            ),
        ),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(10), ready.notified())
        .await
        .unwrap();
    let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
        .await
        .unwrap();
    let success = stored(&f.f, &f.approved.id).await;
    assert_eq!(proposals::proposal(&success).unwrap().state, "completed");
    assert_eq!(
        proposals::proposal(&success)
            .unwrap()
            .owner_continuation
            .as_ref()
            .unwrap()
            .released_turn_id
            .as_deref(),
        Some(current.active_turn.as_ref().unwrap().turn_id.as_str())
    );
    assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
    assert!(
        restart::yield_on_shutdown(&f.f.state.db, &current, &f.worker.id)
            .await
            .unwrap()
    );
    driver.abort();
    if let Err(error) = driver.await {
        assert!(error.is_cancelled());
    }
    // The old runner can observe its released ownership and exit before the
    // abort reaches it. Both orders must leave the same live restart offer.
    let offered = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
        .await
        .unwrap();
    let active = offered.active_turn.as_ref().unwrap();
    assert_eq!(
        active.turn_id,
        current.active_turn.as_ref().unwrap().turn_id
    );
    assert!(active.restart_offer.is_some());
    assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
    offered
}

async fn await_settled(f: &WindowFixture) {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap()
                .active_turn
                .is_none()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn retained_survivor_mutations_keep_original_window_and_carry_rotated_key() {
    use crate::handlers::assistant_nyxagent::survivor;
    for (kind, boundary) in [
        ("capacity", "before_recovery_refusal_retry"),
        ("absence", "before_recovery_window_rotation"),
    ] {
        for drift in ["valid", "events", "replacement"] {
            let script: &[&'static str] = if kind == "capacity" {
                &["capacity_exceeded"]
            } else {
                &[]
            };
            let f = reviewed_window(true, true, script).await;
            if kind == "absence" {
                f.control
                    .http_budget
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                *f.control.lookup_mode.lock().unwrap() = "absence_then_budget".into();
                f.control.lookup_gate.add_permits(3);
            }
            let offered = offer_at_boundary(
                &f,
                if kind == "capacity" {
                    "after_saved_model_refusal"
                } else {
                    "before_retained_model_send"
                },
            )
            .await;
            let original_key = offered
                .active_turn
                .as_ref()
                .unwrap()
                .restart_admission
                .as_ref()
                .unwrap()
                .window
                .as_ref()
                .unwrap()
                .key
                .clone();
            let before = Arc::new(Mutex::new(None::<(Document, i64)>));
            let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let rotated = Arc::new(Mutex::new(None::<String>));
            let observed_before = before.clone();
            let observed_seen = seen.clone();
            let observed_rotated = rotated.clone();
            let completed = Arc::new(tokio::sync::Notify::new());
            let observed_completed = completed.clone();
            let state = f.f.state.clone();
            let initial = original_key.clone();
            let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
                let before = observed_before.clone();
                let seen = observed_seen.clone();
                let rotated = observed_rotated.clone();
                let state = state.clone();
                let initial = initial.clone();
                let completed = observed_completed.clone();
                Box::pin(async move {
                    if at == "after_survivor_runner" {
                        completed.notify_one();
                        return;
                    }
                    if at == "before_budget_continuation" && kind == "absence" {
                        let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                        let window = current
                            .active_turn
                            .as_ref()
                            .unwrap()
                            .restart_admission
                            .as_ref()
                            .unwrap()
                            .window
                            .as_ref()
                            .unwrap();
                        assert_ne!(window.key, initial);
                        assert!(window.terminal);
                        assert!(window.next_continuation.is_none());
                        *rotated.lock().unwrap() = Some(window.key.clone());
                    }
                    if at != boundary || seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    if drift == "replacement" {
                        runtime::replace_window_for_test(&state, &row)
                            .await
                            .unwrap();
                    }
                    let raw = db
                        .collection::<Document>("assistant_conversations")
                        .find_one(doc! {"_id": &row.id})
                        .await
                        .unwrap()
                        .unwrap();
                    let active = raw.get_document("active_turn").unwrap();
                    let attempts = active
                        .get_i32("engine_attempts")
                        .map(i64::from)
                        .or_else(|_| active.get_i64("engine_attempts"))
                        .unwrap();
                    *before.lock().unwrap() = Some((
                        active
                            .get_document("restart_admission")
                            .unwrap()
                            .get_document("window")
                            .unwrap()
                            .clone(),
                        attempts,
                    ));
                    if drift == "events" {
                        db.collection::<Document>("assistant_conversations").update_one(doc! {"_id": &row.id},
                            doc! {"$set": {"active_turn.events.0.text": "Replaced recovery decision evidence"}}).await.unwrap();
                    }
                })
            });
            assert!(
                proposals::RESUME_BOUNDARY
                    .scope(
                        hook,
                        survivor::take_one_for_test(&f.f.state, &offered, workers::instance())
                    )
                    .await
                    .unwrap()
            );
            if drift == "valid" {
                await_settled(&f).await;
                let reply = final_for_window(&f).await;
                assert_eq!(reply.status, "completed");
                let expected = if kind == "capacity" {
                    "Retry continuation completed."
                } else {
                    "Budget continuation completed."
                };
                assert_eq!(reply.text, expected);
                confirmed_reply(
                    &f.f,
                    &reply.turn_id,
                    &reply.id,
                    f.relay.as_ref().unwrap(),
                    expected,
                )
                .await;
                let keys = f.model.keys.lock().unwrap().clone();
                assert_eq!(keys.len(), 3);
                if kind == "capacity" {
                    assert_eq!(keys[1], keys[2]);
                    assert_eq!(
                        f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
                        0
                    );
                } else {
                    let lookups = f.control.lookup_keys.lock().unwrap().clone();
                    assert_eq!(lookups.len(), 2);
                    assert_eq!(lookups[0], original_key);
                    assert_ne!(lookups[0], lookups[1]);
                    assert_eq!(lookups[1], keys[1]);
                    assert_eq!(rotated.lock().unwrap().as_ref(), Some(&keys[1]));
                    assert_ne!(keys[1], keys[2]);
                }
            } else {
                // The old runner must relinquish; inspect the actual durable
                // record before any current recovery can retire it.
                tokio::time::timeout(std::time::Duration::from_secs(30), completed.notified())
                    .await
                    .unwrap();
                let expected = before.lock().unwrap().clone().unwrap();
                let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                    .await
                    .unwrap();
                let raw =
                    f.f.state
                        .db
                        .collection::<Document>("assistant_conversations")
                        .find_one(doc! {"_id": &f.row.id})
                        .await
                        .unwrap()
                        .unwrap();
                let active = raw.get_document("active_turn").unwrap();
                assert_eq!(
                    active
                        .get_document("restart_admission")
                        .unwrap()
                        .get_document("window")
                        .unwrap(),
                    &expected.0
                );
                assert_eq!(
                    active
                        .get_i32("engine_attempts")
                        .map(i64::from)
                        .or_else(|_| active.get_i64("engine_attempts"))
                        .unwrap(),
                    expected.1
                );
                assert!(current.active_turn.is_some());
                assert_eq!(
                    f.model.calls.lock().unwrap().len(),
                    if kind == "capacity" { 2 } else { 1 }
                );
                assert_eq!(
                    f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
                    usize::from(kind == "absence")
                );
            }
            assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
            assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
            assert_eq!(
                f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
                0
            );
            let receipt = stored(&f.f, &f.approved.id).await;
            let p = proposals::proposal(&receipt).unwrap();
            let turn_id = &f.admitted.active_turn.as_ref().unwrap().turn_id;
            assert_eq!(p.state, "completed");
            assert_eq!(receipt.activity_outcome.as_deref(), Some("completed"));
            assert_eq!(
                p.owner_continuation
                    .as_ref()
                    .unwrap()
                    .released_turn_id
                    .as_ref(),
                Some(turn_id)
            );
            assert_eq!(
                p.delivered_turn_id.as_ref(),
                (drift == "valid").then_some(turn_id)
            );
            drop(f.model);
            f.f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn retained_guard_database_errors_keep_operational_cause_without_another_send() {
    for boundary in ["before_budget_continuation", "before_retained_model_send"] {
        for inject_error in [false, true] {
            let f = reviewed_window(true, true, &[]).await;
            f.control
                .http_budget
                .store(true, std::sync::atomic::Ordering::SeqCst);
            *f.control.lookup_mode.lock().unwrap() = "failed_budget".into();
            f.control.lookup_gate.add_permits(1);
            let failure = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let inject = failure.clone();
            let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let witnessed = observed.clone();
            let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
                let failure = inject.clone();
                let observed = witnessed.clone();
                let sends = sends.clone();
                Box::pin(async move {
                    if at != boundary {
                        return;
                    }
                    if at == "before_retained_model_send"
                        && sends.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
                    {
                        return;
                    }
                    if !observed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        failure.store(inject_error, std::sync::atomic::Ordering::SeqCst);
                    }
                })
            });
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                restart::FAIL_RECOVERY_READ.scope(
                    failure.clone(),
                    proposals::RESUME_BOUNDARY.scope(hook, run_window(&f)),
                ),
            )
            .await
            .unwrap();
            assert!(observed.load(std::sync::atomic::Ordering::SeqCst));
            assert!(
                !failure.load(std::sync::atomic::Ordering::SeqCst),
                "the actual owned Mongo read failure must be attempted"
            );
            let reply = final_for_window(&f).await;
            if inject_error {
                assert_eq!(reply.status, "failed");
                assert_eq!(reply.error_code.as_deref(), Some("assistant_unavailable"));
                assert_eq!(
                    reply.error_detail.as_ref().unwrap().stage,
                    if boundary == "before_budget_continuation" {
                        "continuation"
                    } else {
                        "permission_release"
                    }
                );
                assert!(reply.text.is_empty());
            } else {
                assert_eq!(reply.status, "completed");
                assert_eq!(reply.text, "Budget continuation completed.");
                confirmed_reply(
                    &f.f,
                    &reply.turn_id,
                    &reply.id,
                    f.relay.as_ref().unwrap(),
                    &reply.text,
                )
                .await;
            }
            assert_eq!(
                f.model.calls.lock().unwrap().len(),
                if inject_error { 2 } else { 3 }
            );
            assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
            assert_eq!(
                f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
                1
            );
            assert_eq!(
                f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
                0
            );
            let p = stored(&f.f, &f.approved.id).await;
            assert_eq!(proposals::proposal(&p).unwrap().state, "completed");
            assert_eq!(p.activity_outcome.as_deref(), Some("completed"));
            drop(f.model);
            f.f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn retained_replacement_window_cannot_be_cancelled_or_acknowledged_by_prior_request() {
    for boundary in [
        "before_budget_lookup",
        "before_budget_confirmation",
        "before_retained_acceptance",
    ] {
        for replacement in [false, true] {
            let acceptance = boundary == "before_retained_acceptance";
            let script: &[&'static str] = if acceptance {
                &["ambiguous_empty"]
            } else {
                &[]
            };
            let f = reviewed_window(true, true, script).await;
            if acceptance {
                *f.control.lookup_mode.lock().unwrap() = "unknown".into();
            } else {
                f.control
                    .http_budget
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                *f.control.lookup_mode.lock().unwrap() = "failed_budget".into();
            }
            f.control.lookup_gate.add_permits(1);
            let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = seen.clone();
            let replaced = Arc::new(Mutex::new(None::<(String, Document)>));
            let saved = replaced.clone();
            let state = f.f.state.clone();
            let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
                let state = state.clone();
                let seen = observed.clone();
                let replaced = saved.clone();
                Box::pin(async move {
                    if at != boundary || seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    if replacement {
                        let key = runtime::replace_window_for_test(&state, &row)
                            .await
                            .unwrap();
                        let raw = db
                            .collection::<Document>("assistant_conversations")
                            .find_one(doc! {"_id": &row.id})
                            .await
                            .unwrap()
                            .unwrap();
                        let window = raw
                            .get_document("active_turn")
                            .unwrap()
                            .get_document("restart_admission")
                            .unwrap()
                            .get_document("window")
                            .unwrap()
                            .clone();
                        assert_eq!(window.get_str("key").unwrap(), key);
                        assert!(!window.get_bool("accepted").unwrap());
                        assert!(!window.get_bool("terminal").unwrap());
                        *replaced.lock().unwrap() = Some((key, window));
                    }
                })
            });
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                proposals::RESUME_BOUNDARY.scope(hook, run_window(&f)),
            )
            .await
            .unwrap();
            assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
            let keys = f.model.keys.lock().unwrap().clone();
            let lookups = f.control.lookup_keys.lock().unwrap().clone();
            let cancels = f.control.cancel_keys.lock().unwrap().clone();
            assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
            if replacement {
                let (key, expected) = replaced.lock().unwrap().clone().unwrap();
                assert_ne!(key, keys[1]);
                let raw =
                    f.f.state
                        .db
                        .collection::<Document>("assistant_conversations")
                        .find_one(doc! {"_id": &f.row.id})
                        .await
                        .unwrap()
                        .unwrap();
                let active = raw.get_document("active_turn").unwrap();
                assert_eq!(
                    active
                        .get_document("restart_admission")
                        .unwrap()
                        .get_document("window")
                        .unwrap(),
                    &expected
                );
                assert!(
                    active
                        .get("running_response")
                        .is_none_or(|value| value == &bson::Bson::Null)
                );
                assert_eq!(keys.len(), 2);
                assert!(cancels.is_empty());
                assert_eq!(
                    lookups.len(),
                    usize::from(boundary == "before_budget_confirmation")
                );
                assert!(lookups.iter().all(|lookup| lookup == &keys[1]));
                assert!(
                    engine::messages(&f.f.state.db, &f.f.owner, &f.row.id, 30, None)
                        .await
                        .unwrap()
                        .iter()
                        .all(|message| message.role != "assistant"
                            || message.turn_id != f.admitted.active_turn.as_ref().unwrap().turn_id)
                );
            } else {
                let reply = final_for_window(&f).await;
                assert_eq!(lookups, vec![keys[1].clone()]);
                if acceptance {
                    assert_eq!(keys.len(), 2);
                    assert_eq!(cancels, vec![keys[1].clone()]);
                    assert_eq!(reply.status, "failed");
                    assert_eq!(reply.error_code.as_deref(), Some("cancelled"));
                    assert_eq!(reply.text, "Retained first fragment. ");
                } else {
                    assert_eq!(keys.len(), 3);
                    assert_ne!(keys[1], keys[2]);
                    assert!(cancels.is_empty());
                    assert_eq!(reply.status, "completed");
                    assert_eq!(reply.text, "Budget continuation completed.");
                    confirmed_reply(
                        &f.f,
                        &reply.turn_id,
                        &reply.id,
                        f.relay.as_ref().unwrap(),
                        &reply.text,
                    )
                    .await;
                }
            }
            let receipt = stored(&f.f, &f.approved.id).await;
            let p = proposals::proposal(&receipt).unwrap();
            assert_eq!(p.state, "completed");
            assert_eq!(receipt.activity_outcome.as_deref(), Some("completed"));
            assert_eq!(
                p.owner_continuation
                    .as_ref()
                    .unwrap()
                    .released_turn_id
                    .as_deref(),
                Some(f.admitted.active_turn.as_ref().unwrap().turn_id.as_str())
            );
            drop(f.model);
            f.f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn retained_orphan_offer_identity_race_preserves_earlier_and_later_handoffs() {
    use crate::handlers::assistant_nyxagent::survivor;
    for drift in ["worker", "events"] {
        let RetainedSurvivorFixture {
            f,
            row,
            relay: _,
            model,
            control,
            current,
            approved,
            predecessor: _,
        } = released_survivor().await;
        let task_turn = current.active_turn.as_ref().unwrap().turn_id.clone();
        let documents = worker_documents(&f.state.db, &approved).await;
        let stale =
            Utc::now() - chrono::Duration::seconds(engine::ACTIVE_TURN_HEARTBEAT_STALE_SECS + 20);
        f.state
            .db
            .collection::<Document>("assistant_conversations")
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set": {"active_turn.heartbeat_at": bson::DateTime::from_chrono(stale)}},
            )
            .await
            .unwrap();
        let mut ordinary = Vec::new();
        for (text, offset) in [
            ("Earlier scan-race orphan", -1),
            ("Later scan-race orphan", 1),
        ] {
            let orphan = engine::begin_turn(
                &f.state.db,
                &f.owner,
                &engine::TurnRequest {
                    conversation_id: None,
                    text: text.into(),
                    acknowledgement_id: None,
                    retry_of: None,
                    attachment_ids: vec![],
                    agent_id: None,
                    model: None,
                    access_mode: None,
                },
                &f.state.encryption_keys,
            )
            .await
            .unwrap();
            f.state.db.collection::<Document>("assistant_conversations").update_one(engine::WorkerFence::capture(&orphan).unwrap().filter(), doc! {"$set": {"active_turn.heartbeat_at": bson::DateTime::from_chrono(stale + chrono::Duration::seconds(offset))}}).await.unwrap();
            ordinary.push(orphan);
        }
        let target_id = row.id.clone();
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = seen.clone();
        let before = Arc::new(Mutex::new(None::<Document>));
        let saved = before.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, scanned, at| {
            let target_id = target_id.clone();
            let seen = observed.clone();
            let before = saved.clone();
            Box::pin(async move {
                if at != "before_orphan_offer"
                    || scanned.id != target_id
                    || seen.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                let update = if drift == "worker" {
                    doc! {"$set": {"active_turn.worker_instance.id": "rightful-current-worker"}}
                } else {
                    doc! {"$set": {"active_turn.events.0.text": "Current same-ID decision after sorted scan"}}
                };
                db.collection::<Document>("assistant_conversations")
                    .update_one(
                        engine::WorkerFence::capture(&scanned).unwrap().filter(),
                        update,
                    )
                    .await
                    .unwrap();
                let raw = db
                    .collection::<Document>("assistant_conversations")
                    .find_one(doc! {"_id": &target_id})
                    .await
                    .unwrap()
                    .unwrap();
                *before.lock().unwrap() = Some(raw.get_document("active_turn").unwrap().clone());
            })
        });
        let (witness, mut after_turns) = tokio::sync::mpsc::unbounded_channel();
        proposals::RESUME_BOUNDARY
            .scope(
                hook,
                crate::handlers::assistant_team::ORPHAN_AFTER_TURN.scope(
                    witness,
                    crate::handlers::assistant_team::sweep_orphans_for_test(&f.state),
                ),
            )
            .await
            .unwrap();
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(after_turns.try_recv().unwrap(), ordinary[0].id);
        assert_eq!(after_turns.try_recv().unwrap(), ordinary[1].id);
        assert!(after_turns.try_recv().is_err());
        for orphan in ordinary {
            assert!(
                engine::get(&f.state.db, &f.owner, &orphan.id)
                    .await
                    .unwrap()
                    .active_turn
                    .is_none()
            );
            let messages = engine::messages(&f.state.db, &f.owner, &orphan.id, 10, None)
                .await
                .unwrap();
            let replies: Vec<_> = messages
                .iter()
                .filter(|message| message.role == "assistant")
                .collect();
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0].error_code.as_deref(), Some("turn_lost"));
        }
        let raw = f
            .state
            .db
            .collection::<Document>("assistant_conversations")
            .find_one(doc! {"_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            raw.get_document("active_turn").unwrap(),
            before.lock().unwrap().as_ref().unwrap()
        );
        assert_eq!(worker_documents(&f.state.db, &approved).await, documents);
        let rightful = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        let worker_id = rightful
            .active_turn
            .as_ref()
            .unwrap()
            .worker_instance
            .as_ref()
            .unwrap()
            .id
            .clone();
        assert!(
            restart::yield_on_shutdown(&f.state.db, &rightful, &worker_id)
                .await
                .unwrap()
        );
        let offered = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        assert!(
            offered
                .active_turn
                .as_ref()
                .unwrap()
                .restart_admission
                .as_ref()
                .unwrap()
                .retained_recovery_unavailable
        );
        assert!(
            survivor::take_one_for_test(&f.state, &offered, workers::instance())
                .await
                .unwrap()
        );
        let messages = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
            .await
            .unwrap();
        let replies: Vec<_> = messages
            .iter()
            .filter(|message| message.role == "assistant" && message.turn_id == task_turn)
            .collect();
        assert_eq!(replies.len(), 1);
        assert!(replies[0].text.is_empty());
        assert_eq!(replies[0].error_code.as_deref(), Some("outcome_unknown"));
        assert_eq!(model.calls.lock().unwrap().len(), 2);
        assert_eq!(control.lookups.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        drop(model);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_legacy_window_proof_retires_empty_while_keyed_survivor_preserves_continuity() {
    use crate::handlers::assistant_nyxagent::survivor;
    for legacy in [false, true] {
        let RetainedSurvivorFixture {
            f,
            row,
            relay,
            model,
            control,
            current,
            approved,
            predecessor,
        } = released_survivor().await;
        let turn_id = current.active_turn.as_ref().unwrap().turn_id.clone();
        let active = current.active_turn.as_ref().unwrap();
        let original_key = active
            .restart_admission
            .as_ref()
            .unwrap()
            .window
            .as_ref()
            .unwrap()
            .key
            .clone();
        let original_reply = active.reply.as_ref().unwrap().clone();
        if legacy {
            let proof = proposals::legacy_window_identity_for_test(&current)
                .unwrap()
                .unwrap();
            assert_ne!(
                Some(&proof),
                active
                    .restart_admission
                    .as_ref()
                    .unwrap()
                    .window
                    .as_ref()
                    .unwrap()
                    .retained_authority
                    .as_ref()
            );
            f.state.db.collection::<Document>("assistant_conversations")
                .update_one(engine::WorkerFence::capture(&current).unwrap().filter(), doc! {
                    "$set": {"active_turn.restart_admission.window.retained_authority": &proof},
                    "$unset": {"active_turn.execution_permission_resume": "", "active_turn.background_refusal": ""},
                }).await.unwrap();
            let raw = f
                .state
                .db
                .collection::<Document>("assistant_conversations")
                .find_one(doc! {"_id": &row.id})
                .await
                .unwrap()
                .unwrap();
            let active = raw.get_document("active_turn").unwrap();
            assert!(!active.contains_key("execution_permission_resume"));
            assert!(!active.contains_key("background_refusal"));
            assert_eq!(
                active
                    .get_document("restart_admission")
                    .unwrap()
                    .get_document("window")
                    .unwrap()
                    .get_str("retained_authority")
                    .unwrap(),
                proof
            );
        }
        let current = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        assert_eq!(restart::retained_recovery_error(&current).is_some(), legacy);
        assert!(
            restart::yield_on_shutdown(&f.state.db, &current, &predecessor.id)
                .await
                .unwrap()
        );
        let offered = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        let active = offered.active_turn.as_ref().unwrap();
        assert_eq!(
            active
                .restart_admission
                .as_ref()
                .unwrap()
                .retained_recovery_unavailable,
            legacy
        );
        if legacy {
            assert!(active.reply.is_none());
            assert!(
                active
                    .restart_admission
                    .as_ref()
                    .unwrap()
                    .window
                    .as_ref()
                    .unwrap()
                    .input
                    .is_none()
            );
        } else {
            assert_eq!(active.reply.as_ref().unwrap().text, original_reply.text);
            assert_eq!(active.reply.as_ref().unwrap().cursor, original_reply.cursor);
            assert_eq!(
                bson::to_bson(&active.reply.as_ref().unwrap().upstream).unwrap(),
                bson::to_bson(&original_reply.upstream).unwrap()
            );
            assert!(
                active
                    .restart_admission
                    .as_ref()
                    .unwrap()
                    .window
                    .as_ref()
                    .unwrap()
                    .input
                    .is_some()
            );
            control.lookup_gate.add_permits(1);
        }
        assert!(
            survivor::take_one_for_test(&f.state, &offered, workers::instance())
                .await
                .unwrap()
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while engine::get(&f.state.db, &f.owner, &row.id)
                .await
                .unwrap()
                .active_turn
                .is_some()
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let messages = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
            .await
            .unwrap();
        let replies: Vec<_> = messages
            .iter()
            .filter(|message| message.role == "assistant" && message.turn_id == turn_id)
            .collect();
        assert_eq!(replies.len(), 1);
        if legacy {
            assert!(replies[0].text.is_empty());
            assert_eq!(replies[0].error_code.as_deref(), Some("outcome_unknown"));
            assert!(control.lookup_keys.lock().unwrap().is_empty());
        } else {
            assert_eq!(replies[0].status, "completed");
            assert_eq!(
                replies[0].text,
                "Retained first fragment. Retained second fragment."
            );
            assert_eq!(*control.lookup_keys.lock().unwrap(), vec![original_key]);
            confirmed_reply(&f, &turn_id, &replies[0].id, &relay, &replies[0].text).await;
        }
        let receipt = stored(&f, &approved.id).await;
        assert_eq!(
            proposals::proposal(&receipt)
                .unwrap()
                .owner_continuation
                .as_ref()
                .unwrap()
                .released_turn_id
                .as_deref(),
            Some(turn_id.as_str())
        );
        assert_eq!(model.calls.lock().unwrap().len(), 2);
        assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        drop(model);
        f.cleanup().await;
    }
}

//! Accepted stream, checkpoint and terminal ownership use the producing request.
use super::*;

struct StreamDriver {
    task: tokio::task::JoinHandle<()>,
    writes: tokio::sync::mpsc::UnboundedReceiver<bool>,
    events: tokio::sync::broadcast::Receiver<Value>,
    handoffs: tokio::sync::mpsc::UnboundedReceiver<(String, String, String)>,
}

async fn start_driver(
    f: &Fixture,
    row: AssistantConversation,
    hook: proposals::ResumeBoundaryHook,
    failure: Arc<std::sync::atomic::AtomicBool>,
    worker: &'static crate::models::assistant_conversation::EngineWorkerInstance,
) -> StreamDriver {
    let credential = load_credential(f, &row).await;
    let state = f.state.clone();
    let auth = test_utils::test_auth_user(&f.owner);
    let permit = state
        .direct_chat_limiter
        .try_acquire(&f.owner)
        .await
        .unwrap();
    let (sender, events) = tokio::sync::broadcast::channel(256);
    let (witness, handoffs) = tokio::sync::mpsc::unbounded_channel();
    let (writes, checkpoints) = tokio::sync::mpsc::unbounded_channel();
    let settlement_failure = engine::FAIL_AFTER_OWNER_SETTLEMENT
        .try_with(Clone::clone)
        .unwrap_or_else(|_| Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let claim_failure = engine::FAIL_OWNER_COMPLETION_CLAIM_ACK
        .try_with(Clone::clone)
        .unwrap_or_else(|_| Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let claim_deadline = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let before_write = crate::services::assistant_stream_checkpoint::BEFORE_CHECKPOINT_WRITE
        .try_with(Clone::clone)
        .unwrap_or_else(|_| Arc::new(|_| Box::pin(async {})));
    let task = tokio::spawn(crate::services::assistant_stream_checkpoint::BEFORE_CHECKPOINT_WRITE.scope(before_write,engine::FAIL_OWNER_COMPLETION_CLAIM_ACK.scope(claim_failure,engine::OWNER_SETTLEMENT_DEADLINE_EXPIRED.scope(claim_deadline,workers::TEST_WORKER.scope(
        worker,
        engine::FAIL_AFTER_OWNER_SETTLEMENT.scope(
            settlement_failure,
            restart::FAIL_RECOVERY_READ.scope(
                failure,
                proposals::RESUME_BOUNDARY.scope(
                    hook,
                    crate::handlers::assistant_team::OWNER_AFTER_TURN.scope(
                        witness,
                        crate::services::assistant_stream_checkpoint::CHECKPOINT_WRITES.scope(
                            writes,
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
                    ),
                ),
            ),
        ),
    )))));
    StreamDriver {
        task,
        writes: checkpoints,
        events,
        handoffs,
    }
}

// Admission, retained operations and opening the request window precede
// streaming. Only start the checkpoint clock when the model can emit text.
async fn first_checkpoint(driver: &mut StreamDriver, control: &RetainedStreamControl) {
    tokio::select! {
        () = control.started.notified() => {}
        result = &mut driver.task => panic!("driver exited before the model stream started: {result:?}"),
    }
    control.first.add_permits(1);
    checkpoint(driver, true).await;
}

async fn checkpoint(driver: &mut StreamDriver, expected: bool) {
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(6), driver.writes.recv())
            .await
            .unwrap(),
        Some(expected)
    );
}

async fn stop_driver(driver: &mut StreamDriver) {
    tokio::time::timeout(std::time::Duration::from_secs(20), &mut driver.task)
        .await
        .unwrap()
        .unwrap();
}

fn noop() -> proposals::ResumeBoundaryHook {
    Arc::new(|_, _, _| Box::pin(async {}))
}

async fn active_document(f: &WindowFixture) -> Document {
    f.f.state
        .db
        .collection::<Document>("assistant_conversations")
        .find_one(doc! {"_id": &f.row.id})
        .await
        .unwrap()
        .unwrap()
        .get_document("active_turn")
        .unwrap()
        .clone()
}

#[tokio::test]
async fn retained_accepted_stream_reconnect_and_checkpoint_keep_original_request() {
    for fault in [
        "valid",
        "binding",
        "transport",
        "late_delta",
        "binding_database",
    ] {
        let f = reviewed_window(true, true, &[]).await;
        f.control
            .disconnect_after_first
            .store(fault != "late_delta", std::sync::atomic::Ordering::SeqCst);
        f.control.lookup_gate.add_permits(1);
        let before = Arc::new(Mutex::new(None::<Document>));
        let captured = before.clone();
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = seen.clone();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let inject = failure.clone();
        let state = f.f.state.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
            let before = captured.clone();
            let seen = observed.clone();
            let failure = inject.clone();
            let state = state.clone();
            Box::pin(async move {
                if at != "before_retained_response_binding"
                    || seen.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                if fault == "binding" {
                    runtime::replace_window_for_test(&state, &row)
                        .await
                        .unwrap();
                    let raw = db
                        .collection::<Document>("assistant_conversations")
                        .find_one(doc! {"_id": &row.id})
                        .await
                        .unwrap()
                        .unwrap();
                    *before.lock().unwrap() =
                        Some(raw.get_document("active_turn").unwrap().clone());
                } else if fault == "binding_database" {
                    failure.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        });
        let mut driver =
            start_driver(&f.f, f.admitted.clone(), hook, failure.clone(), f.worker).await;
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            f.control.started.notified(),
        )
        .await
        .unwrap();
        let mut old_reply = None;
        if !matches!(fault, "binding" | "binding_database") {
            f.control.first.add_permits(1);
            checkpoint(&mut driver, true).await;
            let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            let active = current.active_turn.as_ref().unwrap();
            let window = active
                .restart_admission
                .as_ref()
                .unwrap()
                .window
                .as_ref()
                .unwrap();
            let reply = active.reply.as_ref().unwrap();
            assert!(window.accepted);
            assert_eq!(reply.text, "Retained first fragment. ");
            assert_eq!(reply.window_key.as_deref(), Some(window.key.as_str()));
            assert_eq!(
                reply.upstream.as_ref().unwrap().response_id,
                active.running_response.as_ref().unwrap().response_id
            );
            old_reply = Some(bson::to_document(reply).unwrap());
            assert_eq!(
                owner_history(&f.f, &f.row.id).await["conversation"]["active_turn"]["reply"]["text"],
                reply.text
            );
            if matches!(fault, "transport" | "late_delta") {
                runtime::replace_window_for_test(&f.f.state, &current)
                    .await
                    .unwrap();
                *before.lock().unwrap() = Some(active_document(&f).await);
            }
            if fault == "late_delta" {
                // Exercise the durable CAS independently of the live publisher:
                // live stale output is refused before it can reach a checkpoint.
                let reply = current
                    .active_turn
                    .as_ref()
                    .unwrap()
                    .reply
                    .as_ref()
                    .unwrap();
                let (writes, mut received) = tokio::sync::mpsc::unbounded_channel();
                let (sender, task) =
                    crate::services::assistant_stream_checkpoint::CHECKPOINT_WRITES
                        .scope(writes, async {
                            crate::services::assistant_stream_checkpoint::start_owned(
                                f.f.state.db.clone(),
                                &current,
                                reply.message_id.clone(),
                                reply.block_id.clone(),
                            )
                            .unwrap()
                        })
                        .await;
                let mut stale = reply.clone();
                stale.cursor += 1;
                stale.text.push_str("Retained second fragment.");
                sender.send_replace(stale);
                assert_eq!(
                    tokio::time::timeout(std::time::Duration::from_secs(6), received.recv())
                        .await
                        .unwrap(),
                    Some(false)
                );
                drop(task);
            }
            f.control.second.add_permits(1);
            if fault == "late_delta" {
                let history = owner_history(&f.f, &f.row.id).await;
                assert!(!history.to_string().contains("Retained second fragment."));
                f.control.finish.add_permits(1);
            }
        }
        stop_driver(&mut driver).await;
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
        let keys = f.model.keys.lock().unwrap().clone();
        assert_eq!(keys.len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        if fault == "valid" || fault == "binding_database" {
            let reply = final_for_window(&f).await;
            let (_, turn, handed_text) = driver.handoffs.try_recv().unwrap();
            assert_eq!(turn, reply.turn_id);
            assert_eq!(handed_text, reply.text);
            assert!(driver.handoffs.try_recv().is_err());
            if fault == "valid" {
                assert_eq!(reply.status, "completed");
                assert_eq!(
                    reply.text,
                    "Retained first fragment. Retained second fragment."
                );
                assert_eq!(
                    *f.control.lookup_keys.lock().unwrap(),
                    vec![keys[1].clone()]
                );
                confirmed_reply(
                    &f.f,
                    &reply.turn_id,
                    &reply.id,
                    f.relay.as_ref().unwrap(),
                    &reply.text,
                )
                .await;
            } else {
                assert_eq!(reply.status, "failed");
                assert_eq!(reply.error_code.as_deref(), Some("assistant_unavailable"));
                assert_eq!(reply.error_detail.as_ref().unwrap().stage, "stream");
                assert!(reply.text.is_empty());
                assert!(f.control.lookup_keys.lock().unwrap().is_empty());
            }
        } else {
            let expected = before.lock().unwrap().clone().unwrap();
            let current = active_document(&f).await;
            assert_eq!(
                current
                    .get_document("restart_admission")
                    .unwrap()
                    .get_document("window")
                    .unwrap(),
                expected
                    .get_document("restart_admission")
                    .unwrap()
                    .get_document("window")
                    .unwrap()
            );
            assert_eq!(current.get("reply"), expected.get("reply"));
            assert_eq!(
                current.get("running_response"),
                expected.get("running_response")
            );
            assert!(driver.handoffs.try_recv().is_err());
            assert!(f.control.lookup_keys.lock().unwrap().is_empty());
            let messages = engine::messages(&f.f.state.db, &f.f.owner, &f.row.id, 30, None)
                .await
                .unwrap();
            assert!(messages.iter().all(|message| message.role != "assistant"
                || message.turn_id != f.admitted.active_turn.as_ref().unwrap().turn_id));
            let events: Vec<_> = std::iter::from_fn(|| driver.events.try_recv().ok()).collect();
            assert!(
                events
                    .iter()
                    .all(|event| event["event"] != "message.completed"
                        && event["event"] != "turn.completed")
            );
            let receipt = stored(&f.f, &f.approved.id).await;
            assert!(
                proposals::proposal(&receipt)
                    .unwrap()
                    .delivered_turn_id
                    .is_none()
            );
            if fault == "late_delta" {
                // An older writer's real A checkpoint is readable BSON, but
                // cannot project text or cursor against current window B.
                f.f.state
                    .db
                    .collection::<Document>("assistant_conversations")
                    .update_one(
                        doc! {"_id": &f.row.id},
                        doc! {"$set": {"active_turn.reply": old_reply.unwrap()}},
                    )
                    .await
                    .unwrap();
                let history = owner_history(&f.f, &f.row.id).await;
                assert!(
                    history["conversation"]["active_turn"]
                        .get("reply")
                        .is_none()
                );
                assert!(!history.to_string().contains("Retained first fragment."));
            }
        }
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_terminal_retry_requires_exact_completion_and_one_handoff() {
    for replacement in [false, true] {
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
        assert!(
            restart::yield_on_shutdown(&f.state.db, &current, &predecessor.id)
                .await
                .unwrap()
        );
        let offered = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        let claimed = restart::claim(&f.state.db, &offered, workers::instance())
            .await
            .unwrap()
            .unwrap();
        let f = WindowFixture {
            f,
            row,
            admitted: claimed,
            approved,
            model,
            control,
            relay: Some(relay),
            worker: workers::instance(),
        };
        f.control.lookup_gate.add_permits(1);
        let ready = Arc::new(tokio::sync::Notify::new());
        let observed = ready.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let released = release.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
            let ready = observed.clone();
            let release = released.clone();
            Box::pin(async move {
                if at == "before_retained_settlement" && replacement {
                    ready.notify_one();
                    release.acquire().await.unwrap().forget();
                }
            })
        });
        let ambiguous = Arc::new(std::sync::atomic::AtomicBool::new(!replacement));
        let mut old = engine::FAIL_AFTER_OWNER_SETTLEMENT
            .scope(
                ambiguous.clone(),
                start_driver(
                    &f.f,
                    f.admitted.clone(),
                    hook,
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    f.worker,
                ),
            )
            .await;
        if replacement {
            tokio::time::timeout(std::time::Duration::from_secs(10), ready.notified())
                .await
                .unwrap();
            let a = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            let a_window = a
                .active_turn
                .as_ref()
                .unwrap()
                .restart_admission
                .as_ref()
                .unwrap()
                .window
                .as_ref()
                .unwrap();
            assert!(a_window.terminal);
            let a_key = a_window.key.clone();
            let b_key = runtime::replace_window_for_test(&f.f.state, &a)
                .await
                .unwrap();
            assert_ne!(a_key, b_key);
            let b = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            assert_eq!(
                b.active_turn.as_ref().unwrap().execution_attempt,
                a.active_turn.as_ref().unwrap().execution_attempt
            );
            *f.control.lookup_mode.lock().unwrap() = "not_found".into();
            *f.control.script.lock().unwrap() = vec!["capacity_exceeded"];
            f.control.lookup_gate.add_permits(1);
            let mut current = start_driver(
                &f.f,
                b,
                noop(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                f.worker,
            )
            .await;
            stop_driver(&mut current).await;
            let saved = final_for_window(&f).await;
            assert_eq!(saved.status, "completed");
            assert_eq!(saved.text, "Retry continuation completed.");
            let handed = current.handoffs.try_recv().unwrap();
            assert_eq!(handed.1, saved.turn_id);
            assert_eq!(handed.2, saved.text);
            assert!(current.handoffs.try_recv().is_err());
            confirmed_reply(
                &f.f,
                &saved.turn_id,
                &saved.id,
                f.relay.as_ref().unwrap(),
                &saved.text,
            )
            .await;
            let durable =
                f.f.state
                    .db
                    .collection::<Document>("assistant_messages")
                    .find_one(doc! {"_id": &saved.id})
                    .await
                    .unwrap()
                    .unwrap();
            assert!(
                durable
                    .get_document("retained_completion")
                    .unwrap()
                    .get_str("handoff_claim")
                    .is_ok()
            );
            release.add_permits(1);
            stop_driver(&mut old).await;
            assert!(old.handoffs.try_recv().is_err());
            assert!(
                !f.relay
                    .as_ref()
                    .unwrap()
                    .receipts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|receipt| {
                        receipt.body["text"].as_str().is_some_and(|text| {
                            text.contains("Retained first fragment. Retained second fragment.")
                        })
                    })
            );
            let events: Vec<_> = std::iter::from_fn(|| old.events.try_recv().ok()).collect();
            assert!(
                events
                    .iter()
                    .all(|event| event["event"] != "message.completed"
                        && event["event"] != "turn.completed")
            );
            assert_eq!(f.model.calls.lock().unwrap().len(), 3);
            assert_eq!(
                f.control.lookup_keys.lock().unwrap().as_slice(),
                &[a_key, b_key]
            );
            assert_eq!(final_for_window(&f).await.text, saved.text);
        } else {
            stop_driver(&mut old).await;
            assert!(
                !ambiguous.load(std::sync::atomic::Ordering::SeqCst),
                "the actual committed settlement acknowledgement must be interrupted"
            );
            let saved = final_for_window(&f).await;
            assert_eq!(
                saved.text,
                "Retained first fragment. Retained second fragment."
            );
            assert_eq!(old.handoffs.try_recv().unwrap().2, saved.text);
            assert!(old.handoffs.try_recv().is_err());
            let events: Vec<_> = std::iter::from_fn(|| old.events.try_recv().ok()).collect();
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event["event"] == "message.completed")
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event["event"] == "block.completed"
                        && event["block"]["text"] == saved.text)
                    .count(),
                1
            );
            confirmed_reply(
                &f.f,
                &saved.turn_id,
                &saved.id,
                f.relay.as_ref().unwrap(),
                &saved.text,
            )
            .await;
            assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        }
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let receipt = stored(&f.f, &f.approved.id).await;
        assert_eq!(
            proposals::proposal(&receipt)
                .unwrap()
                .delivered_turn_id
                .as_deref(),
            Some(f.admitted.active_turn.as_ref().unwrap().turn_id.as_str())
        );
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_budget_database_deadline_is_distinct_from_upstream_timeout() {
    for fault in [
        "valid",
        "lookup_database",
        "confirmation_database",
        "upstream_timeout",
    ] {
        let f = reviewed_window(true, true, &[]).await;
        f.control
            .http_budget
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *f.control.lookup_mode.lock().unwrap() = "failed_budget".into();
        if fault != "upstream_timeout" {
            f.control.lookup_gate.add_permits(1);
        }
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let arm = armed.clone();
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = observed.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
            let armed = arm.clone();
            let observed = seen.clone();
            Box::pin(async move {
                if (fault == "lookup_database" && at == "before_budget_lookup")
                    || (fault == "confirmation_database" && at == "before_budget_confirmation")
                {
                    armed.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if at == "inside_recovery_read"
                    && armed.swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    observed.store(true, std::sync::atomic::Ordering::SeqCst);
                    // The actual owned transaction has entered its DB proof.
                    // Its own bounded deadline, not a guessed test sleep,
                    // decides when this pending read is unavailable.
                    std::future::pending::<()>().await;
                }
            })
        });
        let mut driver = start_driver(
            &f.f,
            f.admitted.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        stop_driver(&mut driver).await;
        let reply = final_for_window(&f).await;
        assert_eq!(
            observed.load(std::sync::atomic::Ordering::SeqCst),
            fault.ends_with("database")
        );
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        let keys = f.model.keys.lock().unwrap().clone();
        if fault == "valid" {
            assert_eq!(keys.len(), 3);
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
        } else {
            assert_eq!(keys.len(), 2);
        }
        let cancellations = f.control.cancel_keys.lock().unwrap().clone();
        if fault.ends_with("database") {
            assert_eq!(reply.status, "failed");
            assert_eq!(reply.error_code.as_deref(), Some("assistant_unavailable"));
            assert_eq!(reply.error_detail.as_ref().unwrap().stage, "reattach");
            assert!(reply.text.is_empty());
            assert!(cancellations.is_empty());
        } else if fault == "upstream_timeout" {
            assert_eq!(cancellations, vec![keys[1].clone()]);
            assert_eq!(reply.status, "failed");
            assert_eq!(reply.error_code.as_deref(), Some("cancelled"));
        } else {
            assert!(cancellations.is_empty());
        }
        assert_eq!(
            f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
            usize::from(fault != "lookup_database")
        );
        assert_eq!(driver.handoffs.try_recv().unwrap().1, reply.turn_id);
        assert!(driver.handoffs.try_recv().is_err());
        drop(f.model);
        f.f.cleanup().await;
    }
}

async fn enroll_ordinary_owner(f: &Fixture, row: &AssistantConversation) -> AssistantConversation {
    use crate::models::assistant_conversation::ReattachDeployment;
    crate::services::security_readiness_service::observe_test_handoff_readiness(&f.state.db, true)
        .await;
    let mut row = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
    let turn_id = row.active_turn.as_ref().unwrap().turn_id.clone();
    let initiating = engine::messages(&f.state.db, &f.owner, &row.id, 20, None)
        .await
        .unwrap()
        .into_iter()
        .find(|message| message.turn_id == turn_id && message.role == "user")
        .unwrap();
    let service = f
        .state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .find_one(doc! {"slug": engine::SERVICE_SLUG})
        .await
        .unwrap()
        .unwrap();
    let start = engine::TurnStart {
        origin: TurnOrigin::User,
        owner_instruction_source: Some(engine::OwnerInstructionSource::FirstPartyOwner),
        ..engine::TurnStart::from(&engine::TurnRequest {
            conversation_id: Some(row.id.clone()),
            text: TASK.into(),
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            agent_id: None,
            model: None,
            access_mode: None,
        })
    };
    row.active_turn.as_mut().unwrap().worker_instance = Some(workers::instance().clone());
    engine::enroll_restart(&mut row, &start, &initiating.id, ReattachDeployment {
        destination_hash: crate::services::platform_manager_contract::NyxAgentDestination::for_service(&service.id, &service.base_url).0,
        limits: serde_json::from_value(json!({"protocol":"nyxagent-reattach-v1","credential_watch":{"interval_seconds":30,"model_request_max_age_seconds":15},"max_events":64,"recent_events":32,"max_event_bytes":65536,"retention_seconds":3600,"max_subscribers_per_response":8,"max_subscribers_per_owner":32})).unwrap(),
    }, false);
    assert_eq!(
        row.active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .as_ref()
            .unwrap()
            .version,
        2
    );
    assert!(!proposals::retained_turn(&row));
    f.state
        .db
        .collection::<AssistantConversation>("assistant_conversations")
        .replace_one(doc! {"_id": &row.id}, &row)
        .await
        .unwrap();
    row
}

#[tokio::test]
async fn acknowledged_not_started_retries_only_its_authenticated_response() {
    for retained in [false, true] {
        for mismatch in [false, true] {
            let (f, row, model, control, relay, approved, worker) = if retained {
                let f = reviewed_window(true, true, &["accepted_created"]).await;
                (
                    f.f,
                    f.admitted,
                    f.model,
                    f.control,
                    f.relay,
                    Some(f.approved),
                    f.worker,
                )
            } else {
                let (f, row) = assistant("ordinary_acknowledged_not_started").await;
                set_task(&f, &row).await;
                let control = RetainedStreamControl::new(false);
                *control.script.lock().unwrap() = vec!["accepted_created"];
                control
                    .script_start
                    .store(1, std::sync::atomic::Ordering::SeqCst);
                let model = controlled_model(&f, false, false, Some(control.clone())).await;
                let row = enroll_ordinary_owner(&f, &row).await;
                (f, row, model, control, None, None, workers::instance())
            };
            *control.lookup_mode.lock().unwrap() = if mismatch {
                "mismatched_not_started"
            } else {
                "not_started"
            }
            .into();
            control.lookup_gate.add_permits(1);
            let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = observed.clone();
            let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
                let seen = seen.clone();
                Box::pin(async move {
                    if at == "before_recovery_window_rotation" {
                        let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                        let active = current.active_turn.as_ref().unwrap();
                        assert!(
                            active
                                .restart_admission
                                .as_ref()
                                .unwrap()
                                .window
                                .as_ref()
                                .unwrap()
                                .accepted
                        );
                        assert!(active.running_response.is_some());
                        assert!(
                            active
                                .reply
                                .as_ref()
                                .and_then(|reply| reply.upstream.as_ref())
                                .is_none()
                        );
                        seen.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                })
            });
            let mut driver = start_driver(
                &f,
                row.clone(),
                hook,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                worker,
            )
            .await;
            stop_driver(&mut driver).await;
            assert_eq!(
                observed.load(std::sync::atomic::Ordering::SeqCst),
                !mismatch
            );
            let keys = model.keys.lock().unwrap().clone();
            let turn_id = &row.active_turn.as_ref().unwrap().turn_id;
            let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
                .await
                .unwrap()
                .into_iter()
                .filter(|message| message.role == "assistant" && &message.turn_id == turn_id)
                .collect();
            assert_eq!(replies.len(), 1);
            if !mismatch {
                assert_eq!(keys.len(), if retained { 3 } else { 2 });
                assert_ne!(keys[keys.len() - 2], keys[keys.len() - 1]);
                assert_eq!(
                    replies[0].status,
                    "completed",
                    "retained={retained}, error={:?}, stage={:?}",
                    replies[0].error_code,
                    replies[0]
                        .error_detail
                        .as_ref()
                        .map(|detail| detail.stage.as_str())
                );
                assert_eq!(replies[0].text, "Retry continuation completed.");
                assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
                if let Some(relay) = &relay {
                    confirmed_reply(&f, turn_id, &replies[0].id, relay, &replies[0].text).await;
                } else {
                    let events: Vec<_> =
                        std::iter::from_fn(|| driver.events.try_recv().ok()).collect();
                    assert_eq!(
                        events
                            .iter()
                            .filter(|event| event["event"] == "message.completed"
                                && event["message_id"] == replies[0].id)
                            .count(),
                        1
                    );
                    assert_eq!(
                        events
                            .iter()
                            .filter(|event| event["event"] == "block.completed"
                                && event["block"]["text"] == replies[0].text)
                            .count(),
                        1
                    );
                }
            } else {
                assert_eq!(keys.len(), if retained { 2 } else { 1 });
                assert_ne!(replies[0].status, "completed");
                assert_eq!(
                    control.cancel_keys.lock().unwrap().as_slice(),
                    &[keys.last().unwrap().clone()]
                );
            }
            assert_eq!(control.lookups.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(
                f.server.received_requests().await.unwrap().len(),
                usize::from(retained)
            );
            if let Some(approved) = approved {
                assert_eq!(
                    proposals::proposal(&stored(&f, &approved.id).await)
                        .unwrap()
                        .state,
                    "completed"
                );
            }
            drop(model);
            f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn retained_capacity_acceptance_audits_only_each_positive_wait_transition() {
    let f = reviewed_window(true, true, &["capacity_exceeded", "accepted_budget"]).await;
    let repeated = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = repeated.clone();
    let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
        let repeated = observed.clone();
        Box::pin(async move {
            if at == "before_retained_acceptance" {
                let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                if let Some(started) = current
                    .active_turn
                    .as_ref()
                    .filter(|turn| turn.waiting_for_capacity)
                    .and_then(|turn| turn.capacity_wait_started_at)
                {
                    while Utc::now().timestamp_millis() <= started.timestamp_millis() {
                        tokio::task::yield_now().await;
                    }
                }
            }
            if at == "before_retained_response_binding"
                && !repeated.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                let key = current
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
                assert!(!current.active_turn.as_ref().unwrap().waiting_for_capacity);
                assert!(current.active_turn.as_ref().unwrap().capacity_wait_ms > 0);
                crate::services::assistant_turn_observability::accepted(&db, &row, Some(&key))
                    .await
                    .unwrap();
                crate::services::assistant_turn_observability::accepted(&db, &row, Some(&key))
                    .await
                    .unwrap();
            }
        })
    });
    let mut driver = start_driver(
        &f.f,
        f.admitted.clone(),
        hook,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        f.worker,
    )
    .await;
    stop_driver(&mut driver).await;
    assert!(repeated.load(std::sync::atomic::Ordering::SeqCst));
    let reply = final_for_window(&f).await;
    assert_eq!(reply.status, "completed");
    assert_eq!(reply.text, "Retry continuation completed.");
    assert_eq!(f.model.calls.lock().unwrap().len(), 4);
    assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(f.f.state.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME).count_documents(doc! {
        "event_type": "assistant_turn_capacity_wait", "event_data.conversation_id": &f.row.id,
        "event_data.turn_id": &reply.turn_id,
    }).await.unwrap(), 1);
    assert_eq!(driver.handoffs.try_recv().unwrap().2, reply.text);
    assert!(driver.handoffs.try_recv().is_err());
    confirmed_reply(
        &f.f,
        &reply.turn_id,
        &reply.id,
        f.relay.as_ref().unwrap(),
        &reply.text,
    )
    .await;
    drop(f.model);
    f.f.cleanup().await;
}

async fn pending_model_card(db: &Database, row: &AssistantConversation) -> String {
    use crate::services::assistant_acknowledgement_service as acks;
    let chat = acks::chat_for_key_version(
        db,
        &row.user_id,
        Some(&row.credential_api_key_id),
        row.credential_version_floor(),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let args = json!({"connection_id":"pending-model-review","operation":"model.generate"});
    let card = acks::request(
        db,
        &chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("nyxid.service_execution"),
            arguments: Some(&args),
            summary: "Review this independent model connection",
            platform: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(card.status, "pending");
    assert_eq!(card.creation_turn_id, chat.turn_id);
    crate::services::assistant_service_execution::observe_legacy_model_refusal_for_test(
        db, &chat, &card,
    )
    .await
    .unwrap();
    assert!(db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION).find_one(doc! {
        "conversation_id": &row.id, "turn_id": chat.turn_id.as_deref(), "kind":"model_attempt", "active":true, "refused_card_id": &card.id,
    }).await.unwrap().is_some());
    card.id
}

#[tokio::test]
async fn retained_operational_image_and_card_failures_do_not_promote_old_answer() {
    for persisted in [false, true] {
        let f = reviewed_window(persisted, persisted, &["base_with_image"]).await;
        f.control
            .tool_images_enabled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let card = Arc::new(Mutex::new(None::<String>));
        let observed_card = card.clone();
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = observed.clone();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let inject = failure.clone();
        let keys = f.model.keys.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
            let card = observed_card.clone();
            let observed = seen.clone();
            let failure = inject.clone();
            let keys = keys.clone();
            Box::pin(async move {
                let target = if persisted {
                    at == "before_recovery_window_rotation"
                } else {
                    at == "before_retained_window" && keys.lock().unwrap().len() == 2
                };
                if target && !observed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    *card.lock().unwrap() = Some(pending_model_card(&db, &row).await);
                    failure.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        });
        if persisted {
            let ready = Arc::new(tokio::sync::Notify::new());
            let reached = ready.clone();
            let calls = f.model.keys.clone();
            let pause: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
                let ready = reached.clone();
                let calls = calls.clone();
                Box::pin(async move {
                    if at == "before_retained_model_send" && calls.lock().unwrap().len() == 2 {
                        ready.notify_one();
                        std::future::pending::<()>().await;
                    }
                })
            });
            let driver = start_driver(
                &f.f,
                f.admitted.clone(),
                pause,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                f.worker,
            )
            .await;
            tokio::time::timeout(std::time::Duration::from_secs(10), ready.notified())
                .await
                .unwrap();
            let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            assert_eq!(
                runtime::image_base_for_test(&f.f.state, &current)
                    .await
                    .unwrap()
                    .as_deref(),
                Some("Base answer before optional image.")
            );
            assert!(
                current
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
                    .ends_with(":images:1")
            );
            assert!(
                restart::yield_on_shutdown(&f.f.state.db, &current, &f.worker.id)
                    .await
                    .unwrap()
            );
            driver.task.abort();
            assert!(driver.task.await.unwrap_err().is_cancelled());
            let offered = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            let claimed = restart::claim(&f.f.state.db, &offered, workers::instance())
                .await
                .unwrap()
                .unwrap();
            *f.control.lookup_mode.lock().unwrap() = "not_found".into();
            f.control.lookup_gate.add_permits(1);
            let mut driver =
                start_driver(&f.f, claimed, hook, failure.clone(), workers::instance()).await;
            stop_driver(&mut driver).await;
            assert_eq!(
                driver.handoffs.try_recv().unwrap().1,
                f.admitted.active_turn.as_ref().unwrap().turn_id
            );
            assert!(driver.handoffs.try_recv().is_err());
        } else {
            let mut driver =
                start_driver(&f.f, f.admitted.clone(), hook, failure.clone(), f.worker).await;
            stop_driver(&mut driver).await;
        }
        assert!(observed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
        assert!(f.control.pending_image.lock().unwrap().is_some());
        let reply = final_for_window(&f).await;
        assert_eq!(reply.status, "failed");
        assert_eq!(reply.error_code.as_deref(), Some("assistant_unavailable"));
        assert_eq!(
            reply.error_detail.as_ref().unwrap().stage,
            if persisted {
                "reattach"
            } else {
                "permission_release"
            }
        );
        assert!(!reply.text.contains("Please review the confirmation card:"));
        let image_id = f.control.pending_image.lock().unwrap().clone().unwrap();
        let image = reply
            .attachments
            .iter()
            .find(|image| image.id == image_id)
            .unwrap();
        assert!(image.image_input.is_none());
        let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        assert_ne!(
            current.context_reset_reason.as_deref(),
            Some("image_input_unavailable")
        );
        assert_eq!(current.context_reset_reason.as_deref(), Some("turn_failed"));
        let card_id = card.lock().unwrap().clone().unwrap();
        let card =
            f.f.state
                .db
                .collection::<Document>("assistant_acknowledgements")
                .find_one(doc! {"_id": &card_id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(card.get_str("status").unwrap(), "pending");
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
            usize::from(persisted)
        );
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        drop(f.model);
        f.f.cleanup().await;
    }
    // The ordinary optional-image failure still preserves its completed base.
    let (f, row) = assistant("ordinary_optional_image_fallback").await;
    set_task(&f, &row).await;
    let control = RetainedStreamControl::new(false);
    control
        .script_start
        .store(1, std::sync::atomic::Ordering::SeqCst);
    control
        .tool_images_enabled
        .store(true, std::sync::atomic::Ordering::SeqCst);
    *control.script.lock().unwrap() = vec!["base_with_image", "invalid_stream"];
    let model = controlled_model(&f, false, false, Some(control.clone())).await;
    let mut driver = start_driver(
        &f,
        row.clone(),
        noop(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        workers::instance(),
    )
    .await;
    stop_driver(&mut driver).await;
    let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 20, None)
        .await
        .unwrap()
        .into_iter()
        .filter(|message| message.role == "assistant")
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].status, "completed");
    assert_eq!(replies[0].text, "Base answer before optional image.");
    assert_eq!(model.calls.lock().unwrap().len(), 2);
    assert!(model.calls.lock().unwrap()[1]["input"].is_array());
    assert_eq!(
        model.calls.lock().unwrap()[1]["input"][0]["content"][1]["type"],
        "input_image"
    );
    assert!(
        model.calls.lock().unwrap()[1]["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("untrusted tool output")
    );
    let image_id = control.pending_image.lock().unwrap().clone().unwrap();
    assert_eq!(
        replies[0]
            .attachments
            .iter()
            .find(|image| image.id == image_id)
            .unwrap()
            .image_input
            .as_deref(),
        Some("unavailable")
    );
    assert_eq!(
        engine::get(&f.state.db, &f.owner, &row.id)
            .await
            .unwrap()
            .context_reset_reason
            .as_deref(),
        Some("image_input_unavailable")
    );
    assert_eq!(driver.handoffs.try_recv().unwrap().2, replies[0].text);
    assert!(driver.handoffs.try_recv().is_err());
    assert!(control.pending_image.lock().unwrap().is_some());
    assert!(f.server.received_requests().await.unwrap().is_empty());
    drop(model);
    f.cleanup().await;
}

async fn connected_frames(receiver: tokio::sync::broadcast::Receiver<Value>) -> Vec<Value> {
    use futures::StreamExt;
    let response = crate::handlers::assistant_nyxagent::subscribe_events_for_test(receiver);
    let mut body = response.into_body().into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    String::from_utf8(bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

#[tokio::test]
async fn retained_connected_publication_fences_each_normal_and_recovered_fragment() {
    for mode in ["normal_delta", "normal_rewrite", "recovered"] {
        let recovered = mode == "recovered";
        for replacement in [false, true] {
            let f = reviewed_window(true, true, &[]).await;
            f.control
                .disconnect_after_first
                .store(recovered, std::sync::atomic::Ordering::SeqCst);
            if recovered {
                *f.control.lookup_mode.lock().unwrap() = "in_progress".into();
            }
            f.control.rewrite_second.store(
                mode == "normal_rewrite",
                std::sync::atomic::Ordering::SeqCst,
            );
            f.control.lookup_gate.add_permits(1);
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let visits = count.clone();
            let publication = Arc::new(tokio::sync::Notify::new());
            let reached = publication.clone();
            let state = f.f.state.clone();
            let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, row, at| {
                let visits = visits.clone();
                let state = state.clone();
                let reached = reached.clone();
                Box::pin(async move {
                    if at == "before_live_text_publication"
                        && visits.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
                    {
                        if replacement {
                            runtime::replace_window_for_test(&state, &row)
                                .await
                                .unwrap();
                        }
                        reached.notify_one();
                    }
                })
            });
            let mut driver = start_driver(
                &f.f,
                f.admitted.clone(),
                hook,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                f.worker,
            )
            .await;
            let frames = tokio::spawn(connected_frames(driver.events.resubscribe()));
            first_checkpoint(&mut driver, &f.control).await;
            f.control.second.add_permits(1);
            f.control.finish.add_permits(1);
            if recovered {
                tokio::time::timeout(std::time::Duration::from_secs(10), publication.notified())
                    .await
                    .unwrap();
                f.control.recovered_finish.add_permits(1);
            }
            stop_driver(&mut driver).await;
            let frames = tokio::time::timeout(std::time::Duration::from_secs(10), frames)
                .await
                .unwrap()
                .unwrap();
            assert!(count.load(std::sync::atomic::Ordering::SeqCst) >= 2);
            let reply_id = &f
                .admitted
                .active_turn
                .as_ref()
                .unwrap()
                .restart_admission
                .as_ref()
                .unwrap()
                .reply_id;
            let block_id = format!("{reply_id}-text");
            assert!(
                frames
                    .iter()
                    .filter(|frame| matches!(
                        frame["event"].as_str(),
                        Some("block.delta" | "block.completed")
                    ))
                    .all(|frame| frame["block_id"] == block_id)
            );
            assert!(
                frames
                    .iter()
                    .filter(|frame| frame["event"] == "message.completed")
                    .all(|frame| frame["message_id"] == *reply_id)
            );
            assert!(
                frames
                    .iter()
                    .filter(|frame| frame["event"] == "turn.completed")
                    .all(|frame| frame["turn_id"]
                        == f.admitted.active_turn.as_ref().unwrap().turn_id)
            );
            if recovered {
                let events = f.control.event_keys.lock().unwrap();
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].1, f.model.keys.lock().unwrap()[1]);
            }

            assert!(frames.iter().any(|frame| frame["event"] == "block.delta"
                && frame["text"] == "Retained first fragment. "));
            if replacement {
                assert!(!frames.iter().any(|frame| {
                    let text = frame.to_string();
                    text.contains("Retained second fragment.")
                        || text.contains("Rewritten retained answer.")
                }));
                assert!(!frames.iter().any(|frame| matches!(
                    frame["event"].as_str(),
                    Some("block.completed" | "message.completed" | "turn.completed")
                )));
                assert!(driver.handoffs.try_recv().is_err());
                let history = owner_history(&f.f, &f.row.id).await;
                assert!(!history.to_string().contains("Retained second fragment."));
                assert!(
                    f.relay
                        .as_ref()
                        .unwrap()
                        .receipts
                        .lock()
                        .unwrap()
                        .is_empty()
                );
            } else {
                let saved = final_for_window(&f).await;
                assert_eq!(saved.status, "completed");
                assert!(
                    frames
                        .iter()
                        .any(|frame| frame["event"] == "block.completed"
                            && frame["block"]["text"] == saved.text)
                );
                assert_eq!(
                    frames
                        .iter()
                        .filter(|frame| frame["event"] == "message.completed"
                            && frame["message_id"] == saved.id)
                        .count(),
                    1
                );
                assert_eq!(driver.handoffs.try_recv().unwrap().2, saved.text);
            }
            assert_eq!(f.model.calls.lock().unwrap().len(), 2);
            assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
            assert_eq!(
                f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
                0
            );
            drop(f.model);
            f.f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn retained_unconfirmed_settlement_withholds_actual_terminal_payload() {
    for retained in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let mut row = f.admitted.clone();
        if !retained {
            let turn = row.active_turn.as_mut().unwrap();
            turn.events.clear();
            turn.execution_permission_resume = false;
            turn.restart_admission = None;
            turn.reply = None;
        }
        let permit =
            f.f.state
                .direct_chat_limiter
                .try_acquire(&f.f.owner)
                .await
                .unwrap();
        let (sender, receiver) = tokio::sync::broadcast::channel(16);
        let frames = tokio::spawn(connected_frames(receiver));
        let result = engine::TurnResult {
            text: "Unconfirmed private local answer".into(),
            session_id: None,
            response_id: None,
            error: None,
        };
        let settled = runtime::complete_turn(
            &f.f.state.db,
            &row,
            &row.active_turn.as_ref().unwrap().turn_id,
            "unconfirmed-message",
            "unconfirmed-block",
            &result,
            permit,
            runtime::Events {
                inflight: None,
                sender,
                cursor: 0,
                reset_notified: false,
                checkpoint: None,
            },
            std::time::Duration::from_millis(1),
            std::future::pending::<AppResult<Option<engine::TurnError>>>,
        )
        .await;
        assert!(matches!(settled, runtime::SettledExecution::Unconfirmed));
        let frames = frames.await.unwrap();
        if retained {
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["code"] == "settlement_unconfirmed")
            );
            assert!(!frames.iter().any(|frame| {
                frame
                    .to_string()
                    .contains("Unconfirmed private local answer")
            }));
            assert!(!frames.iter().any(|frame| matches!(
                frame["event"].as_str(),
                Some("block.completed" | "message.completed" | "turn.completed")
            )));
        } else {
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["event"] == "turn.completed" && frame["status"] == "failed")
            );
        }
        assert_eq!(f.model.calls.lock().unwrap().len(), 1);
        assert!(f.f.server.received_requests().await.unwrap().is_empty());
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn ordinary_enrolled_continuation_preserves_prefix_without_predecessor_cursor() {
    let (f, row) = assistant("ordinary_window_prefix_rotation").await;
    set_task(&f, &row).await;
    let control = RetainedStreamControl::new(true);
    control
        .budget_after_text
        .store(true, std::sync::atomic::Ordering::SeqCst);
    *control.script.lock().unwrap() = vec!["accepted_created"];
    control
        .script_start
        .store(2, std::sync::atomic::Ordering::SeqCst);
    *control.lookup_text.lock().unwrap() = Some("Budget continuation recovered.".into());
    let model = controlled_model(&f, false, false, Some(control.clone())).await;
    let row = enroll_ordinary_owner(&f, &row).await;
    let mut driver = start_driver(
        &f,
        row.clone(),
        noop(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        workers::instance(),
    )
    .await;
    first_checkpoint(&mut driver, &control).await;
    let a = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
    let a_turn = a.active_turn.as_ref().unwrap();
    let a_key = a_turn
        .restart_admission
        .as_ref()
        .unwrap()
        .window
        .as_ref()
        .unwrap()
        .key
        .clone();
    assert_eq!(
        a_turn
            .reply
            .as_ref()
            .unwrap()
            .upstream
            .as_ref()
            .unwrap()
            .window_key,
        a_key
    );
    control.second.add_permits(1);
    control.finish.add_permits(1);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        control.lookup_started.notified(),
    )
    .await
    .unwrap();
    let b = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
    let b_turn = b.active_turn.as_ref().unwrap();
    let b_key = b_turn
        .restart_admission
        .as_ref()
        .unwrap()
        .window
        .as_ref()
        .unwrap()
        .key
        .clone();
    assert_ne!(a_key, b_key);
    assert_eq!(
        b_turn.reply.as_ref().unwrap().window_key.as_deref(),
        Some(b_key.as_str())
    );
    assert!(b_turn.reply.as_ref().unwrap().upstream.is_none());
    assert!(
        b_turn
            .reply
            .as_ref()
            .unwrap()
            .text
            .starts_with("Retained first fragment. ")
    );
    assert_eq!(control.lookup_keys.lock().unwrap().as_slice(), &[b_key]);
    control.lookup_gate.add_permits(1);
    stop_driver(&mut driver).await;
    let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.role == "assistant")
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].status, "completed");
    assert_eq!(
        replies[0].text,
        "Retained first fragment. Retained second fragment.\n\nBudget continuation recovered."
    );
    assert_eq!(driver.handoffs.try_recv().unwrap().2, replies[0].text);
    assert_eq!(model.calls.lock().unwrap().len(), 2);
    assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(f.server.received_requests().await.unwrap().is_empty());
    drop(model);
    f.cleanup().await;
}

#[tokio::test]
async fn retained_http_lookup_catalog_failure_never_becomes_dispatched_uncertainty() {
    for fault in ["catalog_error", "catalog_timeout", "upstream_loss"] {
        let f = reviewed_window(true, true, &[]).await;
        f.control
            .http_budget
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *f.control.lookup_mode.lock().unwrap() = "failed_budget".into();
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = seen.clone();
        let original = Arc::new(Mutex::new(None::<Document>));
        let saved = original.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, _, at| {
            let seen = observed.clone();
            let saved = saved.clone();
            Box::pin(async move {
                if at != "before_http_lookup_catalog"
                    || seen.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                if fault == "catalog_timeout" {
                    std::future::pending::<()>().await;
                }
                if fault == "catalog_error" {
                    let services = db.collection::<Document>("downstream_services");
                    let original = services
                        .find_one(doc! {"slug":engine::SERVICE_SLUG})
                        .await
                        .unwrap();
                    *saved.lock().unwrap() = original;
                    services
                        .update_one(
                            doc! {"slug":engine::SERVICE_SLUG},
                            doc! {"$set":{"name":{"invalid":"catalog decode"}}},
                        )
                        .await
                        .unwrap();
                }
            })
        });
        let mut driver = start_driver(
            &f.f,
            f.admitted.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        stop_driver(&mut driver).await;
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
        let reply = final_for_window(&f).await;
        assert_eq!(reply.status, "failed");
        if fault == "upstream_loss" {
            assert_eq!(
                f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
                1
            );
            // The lookup is uncertain, then the exact original request's
            // cancellation confirms its own terminal cancelled response.
            assert_eq!(reply.error_code.as_deref(), Some("cancelled"));
            assert_eq!(
                f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
                1
            );
        } else {
            assert_eq!(
                f.control.lookups.load(std::sync::atomic::Ordering::SeqCst),
                0
            );
            assert_eq!(
                f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
                0
            );
            assert_eq!(reply.error_code.as_deref(), Some("assistant_unavailable"));
        }
        let original = original.lock().unwrap().take();
        if let Some(original) = original {
            f.f.state
                .db
                .collection::<Document>("downstream_services")
                .replace_one(doc! {"_id":original.get_str("_id").unwrap()}, original)
                .await
                .unwrap();
        }
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_operational_settlement_keeps_independent_model_policy_fact() {
    for operational in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = observed.clone();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let inject = failure.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
            let seen = seen.clone();
            let failure = inject.clone();
            Box::pin(async move {
                if operational && at == "before_retained_model_send" {
                    failure.store(true, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                // The turn's watcher also reports a saved refusal. Recording it
                // once the failed read has ended the run leaves one outcome.
                let boundary = if operational {
                    "after_turn_execution"
                } else {
                    "before_retained_acceptance"
                };
                if at != boundary || seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let request = crate::services::assistant_model_observer::ModelRequest::capture(
                    &db,
                    &row.id,
                    &row.credential_api_key_id,
                    &row.active_turn.as_ref().unwrap().turn_id,
                )
                .await
                .unwrap()
                .unwrap();
                assert!(
                    request
                        .block_policy(
                            "model_policy_denied",
                            &AppError::Forbidden("Operation denied by approval policy".into())
                        )
                        .await
                        .unwrap()
                );
            })
        });
        // Keep the accepted model stream open without text so policy cleanup
        // must cancel this exact request. Its cancelled response cannot replace
        // the policy refusal that caused the cleanup.
        let mut driver =
            start_driver(&f.f, f.admitted.clone(), hook, failure.clone(), f.worker).await;
        stop_driver(&mut driver).await;
        assert!(observed.load(std::sync::atomic::Ordering::SeqCst));
        let reply = final_for_window(&f).await;
        assert_eq!(reply.status, "failed");
        if operational {
            assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
            assert_eq!(reply.error_code.as_deref(), Some("assistant_unavailable"));
            assert_eq!(
                reply.error_detail.as_ref().unwrap().stage,
                "permission_release"
            );
            let saved =
                f.f.state
                    .db
                    .collection::<Document>("assistant_messages")
                    .find_one(doc! {"_id":&reply.id})
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(
                saved
                    .get_document("model_policy_refusal")
                    .unwrap()
                    .get_str("code")
                    .unwrap(),
                "model_policy_denied"
            );
            assert_eq!(
                reply
                    .turn_metadata
                    .as_ref()
                    .unwrap()
                    .failure_reason
                    .as_ref()
                    .unwrap()
                    .stage,
                "permission_release"
            );
        } else {
            assert_eq!(reply.error_code.as_deref(), Some("model_policy_denied"));
            assert_eq!(reply.error_detail.as_ref().unwrap().stage, "model_approval");
        }
        assert_eq!(
            f.model.calls.lock().unwrap().len(),
            if operational { 1 } else { 2 }
        );
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        let cancelled = f.control.cancel_keys.lock().unwrap().clone();
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            cancelled.len()
        );
        if operational {
            assert!(cancelled.is_empty());
        } else {
            assert_eq!(cancelled.len(), 1);
            let actual = f.model.keys.lock().unwrap()[1].clone();
            assert!(cancelled.iter().all(|key| key == &actual));
        }
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_completion_handoff_recovers_claim_and_preserves_done_acknowledgement() {
    use crate::services::assistant_completion_handoff as handoff;
    for after_hook in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let reached = Arc::new(tokio::sync::Notify::new());
        let ready = reached.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
            let ready = ready.clone();
            Box::pin(async move {
                if at == "after_completion_handoff_claim" {
                    ready.notify_one();
                    std::future::pending::<()>().await;
                }
            })
        });
        f.control.first.add_permits(1);
        f.control.second.add_permits(1);
        f.control.finish.add_permits(1);
        let driver = start_driver(
            &f.f,
            f.admitted.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(15), reached.notified())
            .await
            .unwrap();
        let saved = final_for_window(&f).await;
        assert_eq!(saved.status, "completed");
        let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        assert!(current.active_turn.is_none());
        let raw =
            f.f.state
                .db
                .collection::<Document>("assistant_messages")
                .find_one(doc! {"_id":&saved.id})
                .await
                .unwrap()
                .unwrap();
        let context = raw
            .get_document("retained_completion")
            .unwrap()
            .get_document("handoff")
            .unwrap()
            .get_document("context")
            .unwrap();
        let restored: AssistantConversation = bson::from_document(context.clone()).unwrap();
        let turn = restored.active_turn.as_ref().unwrap();
        assert!(turn.reply.is_none());
        assert!(turn.running_response.is_none());
        assert!(
            turn.events
                .iter()
                .all(|event| event.text.is_empty() && event.channel_message.is_none())
        );
        assert!(turn.restart_admission.as_ref().unwrap().window.is_none());
        assert!(restored.nyxagent_session_id.is_none());
        driver.task.abort();
        assert!(driver.task.await.unwrap_err().is_cancelled());
        f.f.state.db.collection::<Document>("assistant_messages").update_one(doc! {"_id":&saved.id},doc! {"$set":{
            "retained_completion.handoff.lease_until":bson::DateTime::from_millis(0),"retained_completion.handoff.available_at":bson::DateTime::from_millis(0)}}).await.unwrap();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (witness, mut handoffs) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(witness, async {
                if after_hook {
                    handoff::FAIL_DONE_ACK
                        .scope(
                            failure.clone(),
                            crate::handlers::assistant_team::recover_completion_handoffs(
                                &f.f.state,
                            ),
                        )
                        .await
                        .unwrap();
                } else {
                    handoff::FAIL_CLAIM_ACK
                        .scope(
                            failure.clone(),
                            crate::handlers::assistant_team::recover_completion_handoffs(
                                &f.f.state,
                            ),
                        )
                        .await
                        .unwrap();
                }
                assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
                crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state)
                    .await
                    .unwrap();
            })
            .await;
        assert_eq!(
            handoffs.try_recv().unwrap(),
            (f.row.id.clone(), saved.turn_id.clone(), saved.text.clone())
        );
        assert!(handoffs.try_recv().is_err());
        let durable =
            f.f.state
                .db
                .collection::<Document>("assistant_messages")
                .find_one(doc! {"_id":&saved.id})
                .await
                .unwrap()
                .unwrap();
        let complete = durable
            .get_document("retained_completion")
            .unwrap()
            .get_document("handoff")
            .unwrap();
        assert!(complete.get_bool("done").unwrap());
        assert!(!complete.contains_key("context"));
        confirmed_reply(
            &f.f,
            &saved.turn_id,
            &saved.id,
            f.relay.as_ref().unwrap(),
            &saved.text,
        )
        .await;
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_failed_ambiguous_settlement_preserves_canonical_cause_and_stage() {
    let f = reviewed_window(false, false, &[]).await;
    let turn = f.admitted.active_turn.as_ref().unwrap();
    let id = Uuid::new_v4().to_string();
    let result = engine::TurnResult {
        text: String::new(),
        session_id: None,
        response_id: None,
        error: Some(engine::TurnError::internal(
            "assistant_unavailable",
            "permit",
        )),
    };
    let lost = Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert!(
        engine::FAIL_AFTER_OWNER_SETTLEMENT
            .scope(
                lost.clone(),
                engine::finish_turn(
                    &f.f.state.db,
                    &f.admitted,
                    &f.admitted.credential_api_key_id,
                    &id,
                    &result
                )
            )
            .await
            .is_err()
    );
    assert!(!lost.load(std::sync::atomic::Ordering::SeqCst));
    let mut retry = result.clone();
    retry.text = "Must not replace the durable failure".into();
    retry.error = Some(engine::TurnError::internal("internal_error", "settlement"));
    let error = engine::finish_turn(
        &f.f.state.db,
        &f.admitted,
        &f.admitted.credential_api_key_id,
        &id,
        &retry,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        (error.code, error.stage.as_str()),
        ("assistant_unavailable", "permit")
    );
    let (witness, mut handoffs) = tokio::sync::mpsc::unbounded_channel();
    crate::handlers::assistant_team::OWNER_AFTER_TURN
        .scope(
            witness,
            crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state),
        )
        .await
        .unwrap();
    let saved = final_for_window(&f).await;
    assert_eq!(saved.turn_id, turn.turn_id);
    assert!(saved.text.is_empty());
    assert_eq!(saved.error_detail.as_ref().unwrap().stage, "permit");
    assert!(handoffs.try_recv().unwrap().2.is_empty());
    assert_eq!(f.model.calls.lock().unwrap().len(), 1);
    assert!(f.f.server.received_requests().await.unwrap().is_empty());
    drop(f.model);
    f.f.cleanup().await;
}

#[tokio::test]
async fn retained_shutdown_and_orphan_sweep_share_canonical_handoff_in_both_orders() {
    for shutdown_first in [false, true] {
        let f = reviewed_window(true, false, &[]).await;
        let mut driver = start_driver(
            &f.f,
            f.admitted.clone(),
            noop(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        first_checkpoint(&mut driver, &f.control).await;
        let live = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        assert!(
            live.active_turn
                .as_ref()
                .unwrap()
                .restart_admission
                .is_none()
        );
        assert_eq!(
            live.active_turn
                .as_ref()
                .unwrap()
                .reply
                .as_ref()
                .unwrap()
                .text,
            "Retained first fragment. "
        );
        driver.task.abort();
        assert!(driver.task.await.unwrap_err().is_cancelled());
        f.f.state.db.collection::<Document>("assistant_conversations").update_one(doc! {"_id":&f.row.id},doc! {"$set":{"active_turn.heartbeat_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(engine::ACTIVE_TURN_HEARTBEAT_STALE_SECS+1))}}).await.unwrap();
        let (witness, mut handed) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(
                witness,
                workers::TEST_WORKER.scope(f.worker, async {
                    if shutdown_first {
                        assert_eq!(
                            crate::settle_shutdown_turns(&f.f.state)
                                .await
                                .unwrap()
                                .len(),
                            1
                        );
                        orphan_and_retained_passes(&f.f.state).await.unwrap();
                    } else {
                        orphan_and_retained_passes(&f.f.state).await.unwrap();
                        assert!(
                            crate::settle_shutdown_turns(&f.f.state)
                                .await
                                .unwrap()
                                .is_empty()
                        );
                    }
                    crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state)
                        .await
                        .unwrap();
                }),
            )
            .await;
        let saved = final_for_window(&f).await;
        assert_eq!(saved.text, "Retained first fragment. ");
        assert_eq!(saved.status, "failed");
        assert_eq!(
            saved.error_detail.as_ref().unwrap().stage,
            if shutdown_first { "shutdown" } else { "sweep" }
        );
        assert_eq!(handed.try_recv().unwrap().2, saved.text);
        assert!(handed.try_recv().is_err());
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_pending_handoff_page_excludes_leased_rows_before_limit() {
    use crate::services::assistant_completion_handoff as handoff;
    let f = reviewed_window(false, false, &[]).await;
    let message_id = Uuid::new_v4().to_string();
    engine::finish_turn(
        &f.f.state.db,
        &f.admitted,
        &f.admitted.credential_api_key_id,
        &message_id,
        &engine::TurnResult {
            text: String::new(),
            session_id: None,
            response_id: None,
            error: Some(engine::TurnError::internal(
                "assistant_unavailable",
                "permit",
            )),
        },
    )
    .await
    .unwrap();
    let messages = f.f.state.db.collection::<Document>("assistant_messages");
    let saved = messages
        .find_one(doc! {"_id":&message_id})
        .await
        .unwrap()
        .unwrap();
    let future = bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(5));
    let rows: Vec<_> = (0..128)
        .map(|index| {
            let mut copy = saved.clone();
            copy.insert("_id", format!("leased-{index}"));
            copy.insert("conversation_id", format!("other-conversation-{index}"));
            let handoff = copy
                .get_document_mut("retained_completion")
                .unwrap()
                .get_document_mut("handoff")
                .unwrap();
            handoff.insert("available_at", future);
            handoff.insert("lease_until", future);
            copy
        })
        .collect();
    messages.insert_many(rows).await.unwrap();
    assert_eq!(
        handoff::pending(&f.f.state.db).await.unwrap(),
        vec![(
            f.f.owner.clone(),
            f.row.id.clone(),
            f.admitted.active_turn.as_ref().unwrap().turn_id.clone()
        )]
    );
    engine::ensure_indexes(&f.f.state.db).await.unwrap();
    use futures::TryStreamExt;
    let indexes: Vec<_> = messages
        .list_indexes()
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(indexes.iter().any(|index| {
        index
            .options
            .as_ref()
            .and_then(|options| options.name.as_deref())
            == Some("assistant_completion_handoff_pending")
    }));
    drop(f.model);
    f.f.cleanup().await;
}

#[tokio::test]
async fn model_callback_generation_keeps_replacement_refusal_for_its_own_finalizer() {
    for survivor in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let ready = Arc::new(tokio::sync::Notify::new());
        let reached = ready.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let gate = release.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
            let ready = reached.clone();
            let gate = gate.clone();
            Box::pin(async move {
                if at == "before_model_callback_finish" {
                    ready.notify_one();
                    gate.acquire().await.unwrap().forget();
                }
            })
        });
        f.control.first.add_permits(1);
        f.control.second.add_permits(1);
        f.control.finish.add_permits(1);
        let mut old = start_driver(
            &f.f,
            f.admitted.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
            .await
            .unwrap();
        let a = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        let a_key = a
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
        let marker_id = a
            .active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .as_ref()
            .unwrap()
            .reply_id
            .clone();
        let markers =
            f.f.state
                .db
                .collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
        let a_marker = markers
            .find_one(doc! {"_id":&marker_id})
            .await
            .unwrap()
            .unwrap();
        let a_generation = a_marker.get_str("generation").unwrap().to_owned();
        let b_key = runtime::replace_window_for_test(&f.f.state, &a)
            .await
            .unwrap();
        let mut b = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        assert_eq!(
            b.active_turn.as_ref().unwrap().execution_attempt,
            a.active_turn.as_ref().unwrap().execution_attempt
        );
        let b_generation =
            crate::services::assistant_service_execution::begin_model_attempt(&f.f.state.db, &b)
                .await
                .unwrap();
        assert_ne!(a_generation, b_generation);
        let card = pending_model_card(&f.f.state.db, &b).await;
        let b_before = markers
            .find_one(doc! {"_id":&marker_id})
            .await
            .unwrap()
            .unwrap();
        release.add_permits(1);
        stop_driver(&mut old).await;
        assert!(old.handoffs.try_recv().is_err());
        assert_eq!(
            markers
                .find_one(doc! {"_id":&marker_id})
                .await
                .unwrap()
                .unwrap(),
            b_before
        );
        assert!(
            crate::services::assistant_service_execution::finish_model_attempt(
                &f.f.state.db,
                &a_generation,
                &a,
                Some(&a_key)
            )
            .await
            .is_err()
        );
        if survivor {
            assert!(
                restart::yield_on_shutdown(&f.f.state.db, &b, &f.worker.id)
                    .await
                    .unwrap()
            );
            let offered = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
                .await
                .unwrap();
            b = restart::claim(&f.f.state.db, &offered, workers::instance())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                crate::services::assistant_service_execution::model_attempt_for_recovery(
                    &f.f.state.db,
                    &b,
                    &b_key
                )
                .await
                .unwrap()
                .as_deref(),
                Some(b_generation.as_str())
            );
        }
        assert_eq!(
            crate::services::assistant_service_execution::finish_model_attempt(
                &f.f.state.db,
                &b_generation,
                &b,
                Some(&b_key)
            )
            .await
            .unwrap()
            .as_deref(),
            Some("Review this independent model connection")
        );
        assert!(
            crate::services::assistant_service_execution::finish_model_attempt(
                &f.f.state.db,
                &b_generation,
                &b,
                Some(&b_key)
            )
            .await
            .unwrap()
            .is_none()
        );
        let current = markers
            .find_one(doc! {"_id":&marker_id})
            .await
            .unwrap()
            .unwrap();
        assert!(!current.get_bool("active").unwrap());
        assert_eq!(current.get_str("refused_card_id").unwrap(), card);
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_handoff_invocation_revalidates_expired_claim_in_both_winner_orders() {
    for recovery_wins in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let ready = Arc::new(tokio::sync::Notify::new());
        let reached = ready.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let gate = release.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
            let ready = reached.clone();
            let gate = gate.clone();
            Box::pin(async move {
                if at == "after_completion_handoff_claim" {
                    ready.notify_one();
                    gate.acquire().await.unwrap().forget();
                }
            })
        });
        f.control.first.add_permits(1);
        f.control.second.add_permits(1);
        f.control.finish.add_permits(1);
        let mut original = start_driver(
            &f.f,
            f.admitted.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
            .await
            .unwrap();
        let saved = final_for_window(&f).await;
        let (witness, mut recoveries) = tokio::sync::mpsc::unbounded_channel();
        if recovery_wins {
            f.f.state.db.collection::<Document>("assistant_messages").update_one(doc! {"_id":&saved.id},doc! {"$set":{
                "retained_completion.handoff.lease_until":bson::DateTime::from_millis(0),"retained_completion.handoff.available_at":bson::DateTime::from_millis(0)}}).await.unwrap();
        }
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(
                witness,
                crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state),
            )
            .await
            .unwrap();
        if recovery_wins {
            assert_eq!(recoveries.try_recv().unwrap().2, saved.text);
        } else {
            assert!(recoveries.try_recv().is_err());
        }
        release.add_permits(1);
        stop_driver(&mut original).await;
        if recovery_wins {
            assert!(original.handoffs.try_recv().is_err());
        } else {
            assert_eq!(original.handoffs.try_recv().unwrap().2, saved.text);
        }
        assert!(original.handoffs.try_recv().is_err());
        assert!(recoveries.try_recv().is_err());
        crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state)
            .await
            .unwrap();
        let raw =
            f.f.state
                .db
                .collection::<Document>("assistant_messages")
                .find_one(doc! {"_id":&saved.id})
                .await
                .unwrap()
                .unwrap();
        assert!(
            raw.get_document("retained_completion")
                .unwrap()
                .get_document("handoff")
                .unwrap()
                .get_bool("done")
                .unwrap()
        );
        confirmed_reply(
            &f.f,
            &saved.turn_id,
            &saved.id,
            f.relay.as_ref().unwrap(),
            &saved.text,
        )
        .await;
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_outer_runner_unconfirmed_claim_withholds_terminal_and_handoff() {
    let f = reviewed_window(true, true, &[]).await;
    let failure = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut driver = engine::FAIL_OWNER_COMPLETION_CLAIM_ACK
        .scope(
            failure.clone(),
            start_driver(
                &f.f,
                f.admitted.clone(),
                noop(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                f.worker,
            ),
        )
        .await;
    let frames = tokio::spawn(connected_frames(driver.events.resubscribe()));
    f.control.first.add_permits(1);
    f.control.second.add_permits(1);
    f.control.finish.add_permits(1);
    stop_driver(&mut driver).await;
    assert!(
        !failure.load(std::sync::atomic::Ordering::SeqCst),
        "the real committed completion-claim acknowledgement must be lost"
    );
    let frames = frames.await.unwrap();
    assert!(
        frames
            .iter()
            .any(|frame| frame["code"] == "settlement_unconfirmed")
    );
    assert!(!frames.iter().any(|frame| matches!(
        frame["event"].as_str(),
        Some("block.completed" | "message.completed" | "turn.completed")
    )));
    assert!(driver.handoffs.try_recv().is_err());
    let saved = final_for_window(&f).await;
    assert_eq!(saved.status, "completed");
    let raw =
        f.f.state
            .db
            .collection::<Document>("assistant_messages")
            .find_one(doc! {"_id":&saved.id})
            .await
            .unwrap()
            .unwrap();
    let completion = raw.get_document("retained_completion").unwrap();
    assert!(completion.get_str("handoff_claim").is_ok());
    assert!(
        !completion
            .get_document("handoff")
            .unwrap()
            .get_bool("done")
            .unwrap()
    );
    let (witness, mut handed) = tokio::sync::mpsc::unbounded_channel();
    crate::handlers::assistant_team::OWNER_AFTER_TURN
        .scope(witness, async {
            crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state)
                .await
                .unwrap();
            crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state)
                .await
                .unwrap();
        })
        .await;
    assert_eq!(handed.try_recv().unwrap().2, saved.text);
    assert!(handed.try_recv().is_err());
    confirmed_reply(
        &f.f,
        &saved.turn_id,
        &saved.id,
        f.relay.as_ref().unwrap(),
        &saved.text,
    )
    .await;
    assert_eq!(f.model.calls.lock().unwrap().len(), 2);
    assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
    drop(f.model);
    f.f.cleanup().await;
}

async fn pause_actual_stop_after_commit(
    f: &WindowFixture,
) -> (
    AssistantConversation,
    tokio::task::JoinHandle<AppResult<Option<AssistantConversation>>>,
    Arc<tokio::sync::Semaphore>,
) {
    let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
        .await
        .unwrap();
    let ready = Arc::new(tokio::sync::Notify::new());
    let reached = ready.clone();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = release.clone();
    let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, row, at| {
        let ready = reached.clone();
        let gate = gate.clone();
        Box::pin(async move {
            if at == "after_stop_flag_commit" {
                assert!(row.active_turn.as_ref().unwrap().stop_requested);
                ready.notify_one();
                gate.acquire().await.unwrap().forget();
            }
        })
    });
    let state = f.f.state.clone();
    let task = tokio::spawn(proposals::RESUME_BOUNDARY.scope(hook, async move {
        engine::request_stop_row_target(&state.db, &current).await
    }));
    tokio::time::timeout(std::time::Duration::from_secs(10), ready.notified())
        .await
        .unwrap();
    let stopped = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
        .await
        .unwrap();
    assert!(stopped.active_turn.as_ref().unwrap().stop_requested);
    (stopped, task, release)
}

#[tokio::test]
async fn retained_direct_survivor_postcommit_read_failure_keeps_canonical_handoff() {
    for failure in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let mut driver = start_driver(
            &f.f,
            f.admitted.clone(),
            noop(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        first_checkpoint(&mut driver, &f.control).await;
        let current = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        driver.task.abort();
        assert!(driver.task.await.unwrap_err().is_cancelled());
        assert!(
            restart::yield_on_shutdown(&f.f.state.db, &current, &f.worker.id)
                .await
                .unwrap()
        );
        f.f.state
            .db
            .collection::<Document>("assistant_conversations")
            .update_one(
                doc! {"_id":&f.row.id},
                doc! {"$set":{"active_turn.queue_deadline":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        let offered = engine::get(&f.f.state.db, &f.f.owner, &f.row.id)
            .await
            .unwrap();
        assert!(runtime::expired_handoff(&offered).is_some());
        let reply_id = offered
            .active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .as_ref()
            .unwrap()
            .reply_id
            .clone();
        let fault = Arc::new(std::sync::atomic::AtomicBool::new(failure));
        let (witness, mut handed) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(witness, async {
                let result = engine::FAIL_OWNER_COMPLETION_READ
                    .scope(
                        fault.clone(),
                        crate::handlers::assistant_nyxagent::survivor::take_one_for_test(
                            &f.f.state,
                            &offered,
                            workers::instance(),
                        ),
                    )
                    .await;
                if failure {
                    assert!(result.is_err());
                    assert!(!fault.load(std::sync::atomic::Ordering::SeqCst));
                    assert!(handed.try_recv().is_err());
                } else {
                    assert!(result.unwrap());
                }
                // This is the normal recovery caller after active-turn removal.
                orphan_and_retained_passes(&f.f.state).await.unwrap();
                orphan_and_retained_passes(&f.f.state).await.unwrap();
            })
            .await;
        let saved = final_for_window(&f).await;
        assert_eq!(saved.id, reply_id);
        assert_eq!(saved.text, "Retained first fragment. ");
        assert_eq!(saved.error_code.as_deref(), Some("outcome_unknown"));
        assert_eq!(saved.error_detail.as_ref().unwrap().stage, "claim_deadline");
        assert_eq!(handed.try_recv().unwrap().2, saved.text);
        assert!(handed.try_recv().is_err());
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_enrolled_stop_shutdown_and_sweep_share_deterministic_receipt_in_both_orders() {
    for shutdown_first in [false, true] {
        let f = reviewed_window(true, true, &[]).await;
        let mut driver = start_driver(
            &f.f,
            f.admitted.clone(),
            noop(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            f.worker,
        )
        .await;
        first_checkpoint(&mut driver, &f.control).await;
        driver.task.abort();
        assert!(driver.task.await.unwrap_err().is_cancelled());
        let (stopped, stop, release) = pause_actual_stop_after_commit(&f).await;
        let reply_id = stopped
            .active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .as_ref()
            .unwrap()
            .reply_id
            .clone();
        f.f.state
            .db
            .collection::<Document>("assistant_conversations")
            .update_one(
                doc! {"_id":&f.row.id},
                doc! {"$set":{"active_turn.heartbeat_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        let (witness, mut handed) = tokio::sync::mpsc::unbounded_channel();
        let (error_witness, mut errors) = tokio::sync::mpsc::unbounded_channel();
        let handoff = crate::handlers::assistant_team::OWNER_AFTER_TURN.scope(
            witness,
            workers::TEST_WORKER.scope(f.worker, async {
                if shutdown_first {
                    assert_eq!(
                        crate::settle_shutdown_turns(&f.f.state)
                            .await
                            .unwrap()
                            .len(),
                        1
                    );
                    orphan_and_retained_passes(&f.f.state).await.unwrap();
                } else {
                    orphan_and_retained_passes(&f.f.state).await.unwrap();
                    assert!(
                        crate::settle_shutdown_turns(&f.f.state)
                            .await
                            .unwrap()
                            .is_empty()
                    );
                }
            }),
        );
        crate::handlers::assistant_team::OWNER_AFTER_TURN_FACTS
            .scope(error_witness, handoff)
            .await;
        release.add_permits(1);
        stop.await.unwrap().unwrap();
        let saved = final_for_window(&f).await;
        assert_eq!(saved.id, reply_id);
        assert_eq!(saved.text, "Retained first fragment. ");
        assert_eq!(saved.error_code.as_deref(), Some("cancelled"));
        assert_eq!(saved.error_detail.as_ref().unwrap().stage, "stop");
        assert_eq!(handed.try_recv().unwrap().2, saved.text);
        assert_eq!(
            errors.try_recv().unwrap(),
            (
                f.row.id.clone(),
                saved.turn_id.clone(),
                Some(("cancelled".into(), "stop".into()))
            )
        );
        assert!(errors.try_recv().is_err());
        assert!(handed.try_recv().is_err());
        let error = engine::finish_turn(
            &f.f.state.db,
            &stopped,
            &stopped.credential_api_key_id,
            &reply_id,
            &engine::TurnResult {
                text: "Obsolete replay must not be used".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((error.code, error.stage.as_str()), ("cancelled", "stop"));
        crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state)
            .await
            .unwrap();
        assert_eq!(final_for_window(&f).await.text, saved.text);
        assert_eq!(
            f.control.cancels.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_orphan_postcommit_failure_preserves_earlier_middle_later_hooks() {
    let f = reviewed_window(true, true, &[]).await;
    let mut driver = start_driver(
        &f.f,
        f.admitted.clone(),
        noop(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        f.worker,
    )
    .await;
    first_checkpoint(&mut driver, &f.control).await;
    driver.task.abort();
    assert!(driver.task.await.unwrap_err().is_cancelled());
    let (_, stop, release) = pause_actual_stop_after_commit(&f).await;
    let stale =
        Utc::now() - chrono::Duration::seconds(engine::ACTIVE_TURN_HEARTBEAT_STALE_SECS + 10);
    let mut others = Vec::new();
    for (offset, text) in [(-1, "Earlier actual orphan"), (1, "Later actual orphan")] {
        let row = engine::begin_turn(
            &f.f.state.db,
            &f.f.owner,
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
            &f.f.state.encryption_keys,
        )
        .await
        .unwrap();
        f.f.state.db.collection::<Document>("assistant_conversations").update_one(engine::WorkerFence::capture(&row).unwrap().filter(),doc! {"$set":{"active_turn.heartbeat_at":bson::DateTime::from_chrono(stale+chrono::Duration::seconds(offset))}}).await.unwrap();
        others.push(row);
    }
    f.f.state
        .db
        .collection::<Document>("assistant_conversations")
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.heartbeat_at":bson::DateTime::from_chrono(stale)}},
        )
        .await
        .unwrap();
    let (fault, (witness, mut handed)) = (
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
        tokio::sync::mpsc::unbounded_channel(),
    );
    let (orphan, mut swept) = tokio::sync::mpsc::unbounded_channel();
    crate::handlers::assistant_team::OWNER_AFTER_TURN
        .scope(
            witness,
            crate::handlers::assistant_team::ORPHAN_AFTER_TURN.scope(orphan, async {
                let first = engine::FAIL_OWNER_COMPLETION_READ
                    .scope(fault.clone(), orphan_and_retained_passes(&f.f.state))
                    .await;
                assert!(first.is_err());
                assert!(!fault.load(std::sync::atomic::Ordering::SeqCst));
                assert_eq!(swept.try_recv().unwrap(), others[0].id);
                assert!(
                    engine::get(&f.f.state.db, &f.f.owner, &others[1].id)
                        .await
                        .unwrap()
                        .active_turn
                        .is_some()
                );
                orphan_and_retained_passes(&f.f.state).await.unwrap();
                assert_eq!(swept.try_recv().unwrap(), others[1].id);
                assert!(swept.try_recv().is_err());
            }),
        )
        .await;
    release.add_permits(1);
    stop.await.unwrap().unwrap();
    let hooks: Vec<_> = std::iter::from_fn(|| handed.try_recv().ok()).collect();
    assert_eq!(hooks.len(), 3);
    for row in [&others[0], &f.row, &others[1]] {
        assert_eq!(hooks.iter().filter(|hook| hook.0 == row.id).count(), 1);
    }
    let saved = final_for_window(&f).await;
    assert_eq!(saved.text, "Retained first fragment. ");
    assert_eq!(saved.error_code.as_deref(), Some("cancelled"));
    assert_eq!(
        hooks.iter().find(|hook| hook.0 == f.row.id).unwrap().2,
        saved.text
    );
    assert_eq!(f.model.calls.lock().unwrap().len(), 2);
    assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
    drop(f.model);
    f.f.cleanup().await;
}

async fn orphan_and_retained_passes(state: &crate::AppState) -> AppResult<()> {
    let ordinary = crate::handlers::assistant_team::sweep_orphans_for_test(state).await;
    crate::handlers::assistant_team::recover_completion_handoffs(state).await?;
    ordinary
}

#[path = "proposal_owner_recovery_isolation_tests.rs"]
mod recovery_isolation;

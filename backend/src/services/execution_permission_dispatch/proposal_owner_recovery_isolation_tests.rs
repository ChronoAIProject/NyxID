//! Independent ordinary maintenance and retained receipt recovery.
use super::*;
use crate::services::assistant_completion_handoff as handoff;

async fn committed_pending() -> (
    WindowFixture,
    crate::models::assistant_message::AssistantMessage,
) {
    let f = reviewed_window(true, true, &[]).await;
    let ready = Arc::new(tokio::sync::Notify::new());
    let reached = ready.clone();
    let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
        let ready = reached.clone();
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
    tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
        .await
        .unwrap();
    let saved = final_for_window(&f).await;
    driver.task.abort();
    assert!(driver.task.await.unwrap_err().is_cancelled());
    f.f.state.db.collection::<Document>("assistant_messages").update_one(doc! {"_id":&saved.id},doc! {"$set":{
        "retained_completion.handoff.lease_until":bson::DateTime::from_millis(0),"retained_completion.handoff.available_at":bson::DateTime::from_millis(0)}}).await.unwrap();
    (f, saved)
}

async fn ordinary_orphans(f: &Fixture) -> Vec<AssistantConversation> {
    let mut rows = Vec::new();
    for text in [
        "First independent ordinary turn",
        "Second independent ordinary turn",
    ] {
        let row = engine::begin_turn(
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
        f.state.db.collection::<Document>("assistant_conversations").update_one(engine::WorkerFence::capture(&row).unwrap().filter(),doc! {"$set":{
            "active_turn.heartbeat_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(engine::ACTIVE_TURN_HEARTBEAT_STALE_SECS+1))}}).await.unwrap();
        rows.push(row);
    }
    rows
}

fn held_receipt(
    ready: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
) -> proposals::ResumeBoundaryHook {
    Arc::new(move |_, _, at| {
        let ready = ready.clone();
        let release = release.clone();
        Box::pin(async move {
            if at == "after_completion_handoff_claim" {
                ready.notify_one();
                release.acquire().await.unwrap().forget();
            }
        })
    })
}

async fn assert_ordinary_committed(
    f: &Fixture,
    rows: &[AssistantConversation],
    hooks: &[(String, String, String)],
) {
    for row in rows {
        assert!(
            engine::get(&f.state.db, &f.owner, &row.id)
                .await
                .unwrap()
                .active_turn
                .is_none()
        );
        assert_eq!(hooks.iter().filter(|hook| hook.0 == row.id).count(), 1);
        let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 10, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.role == "assistant")
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].error_code.as_deref(), Some("turn_lost"));
    }
}

#[tokio::test]
async fn ordinary_shutdown_handoffs_survive_retained_scan_failure_and_stalled_hook() {
    for stall in [false, true] {
        let (f, saved) = committed_pending().await;
        let rows = ordinary_orphans(&f.f).await;
        let (witness, mut hooks) = tokio::sync::mpsc::unbounded_channel();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(!stall));
        let inject = failure.clone();
        let ready = Arc::new(tokio::sync::Notify::new());
        let reached = ready.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let gate = release.clone();
        let state = f.f.state.clone();
        let task = tokio::spawn(handoff::FAIL_PENDING_SCAN.scope(
            inject,
            crate::handlers::assistant_team::OWNER_AFTER_TURN.scope(
                witness,
                proposals::RESUME_BOUNDARY.scope(held_receipt(reached, gate), async move {
                    crate::settle_shutdown_turns(&state).await
                }),
            ),
        ));
        let mut observed = Vec::new();
        if stall {
            tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
                .await
                .unwrap();
            assert!(!task.is_finished());
            observed.extend(std::iter::from_fn(|| hooks.try_recv().ok()));
            assert_eq!(observed.len(), 2);
            assert_ordinary_committed(&f.f, &rows, &observed).await;
            release.add_permits(1);
        }
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(20), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .len(),
            2
        );
        observed.extend(std::iter::from_fn(|| hooks.try_recv().ok()));
        assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
        assert_ordinary_committed(&f.f, &rows, &observed).await;
        assert_eq!(
            observed.iter().filter(|hook| hook.0 == f.row.id).count(),
            usize::from(stall)
        );
        let (witness, mut recovered) = tokio::sync::mpsc::unbounded_channel();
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
        if stall {
            assert!(recovered.try_recv().is_err());
        } else {
            assert_eq!(recovered.try_recv().unwrap().2, saved.text);
            assert!(recovered.try_recv().is_err());
        }
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn ordinary_orphan_handoffs_progress_independently_of_retained_recovery() {
    for stall in [false, true] {
        let (f, saved) = committed_pending().await;
        let rows = ordinary_orphans(&f.f).await;
        let (witness, mut hooks) = tokio::sync::mpsc::unbounded_channel();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(!stall));
        let inject = failure.clone();
        let ready = Arc::new(tokio::sync::Notify::new());
        let reached = ready.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let gate = release.clone();
        let state = f.f.state.clone();
        let (recovered, mut retained_hooks) = tokio::sync::mpsc::unbounded_channel();
        let recovery = tokio::spawn(handoff::FAIL_PENDING_SCAN.scope(
            inject,
            crate::handlers::assistant_team::OWNER_AFTER_TURN.scope(
                recovered,
                proposals::RESUME_BOUNDARY.scope(held_receipt(reached, gate), async move {
                    crate::handlers::assistant_team::recover_completion_handoffs(&state).await
                }),
            ),
        ));
        if stall {
            tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
                .await
                .unwrap();
        }
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(
                witness,
                crate::handlers::assistant_team::sweep_orphans_for_test(&f.f.state),
            )
            .await
            .unwrap();
        let ordinary: Vec<_> = std::iter::from_fn(|| hooks.try_recv().ok()).collect();
        assert_eq!(ordinary.len(), 2);
        assert_ordinary_committed(&f.f, &rows, &ordinary).await;
        if stall {
            assert!(!recovery.is_finished());
            assert!(retained_hooks.try_recv().is_err());
            release.add_permits(1);
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(15), recovery)
            .await
            .unwrap()
            .unwrap();
        if stall {
            result.unwrap();
            assert_eq!(retained_hooks.try_recv().unwrap().2, saved.text);
        } else {
            assert!(result.is_err());
        }
        assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
        assert!(retained_hooks.try_recv().is_err());
        let (witness, mut repaired) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(
                witness,
                crate::handlers::assistant_team::recover_completion_handoffs(&f.f.state),
            )
            .await
            .unwrap();
        if stall {
            assert!(repaired.try_recv().is_err());
        } else {
            assert_eq!(repaired.try_recv().unwrap().2, saved.text);
            assert!(repaired.try_recv().is_err());
        }
        assert_eq!(f.model.calls.lock().unwrap().len(), 2);
        assert_eq!(f.f.server.received_requests().await.unwrap().len(), 1);
        drop(f.model);
        f.f.cleanup().await;
    }
}

#[tokio::test]
async fn ordinary_enrolled_lookup_retries_local_preparation_without_cancelling() {
    for timeout in [false, true] {
        let (f, row) = assistant("ordinary_lookup_preparation_retry").await;
        let control = RetainedStreamControl::new(false);
        *control.script.lock().unwrap() = vec!["accepted_created"];
        control
            .script_start
            .store(1, std::sync::atomic::Ordering::SeqCst);
        control.lookup_gate.add_permits(1);
        let model = controlled_model(&f, false, false, Some(control.clone())).await;
        let row = enroll_ordinary_owner(&f, &row).await;
        let visits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = visits.clone();
        let saved = Arc::new(Mutex::new(None::<Document>));
        let original = saved.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, _, at| {
            let visits = observed.clone();
            let saved = original.clone();
            Box::pin(async move {
                if at != "before_http_lookup_catalog" {
                    return;
                }
                let attempt = visits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if attempt == 0 {
                    if timeout {
                        std::future::pending::<()>().await;
                    }
                    let services = db.collection::<Document>("downstream_services");
                    let before = services
                        .find_one(doc! {"slug":engine::SERVICE_SLUG})
                        .await
                        .unwrap()
                        .unwrap();
                    *saved.lock().unwrap() = Some(before);
                    services
                        .update_one(
                            doc! {"slug":engine::SERVICE_SLUG},
                            doc! {"$set":{"name":{"invalid":"local decode"}}},
                        )
                        .await
                        .unwrap();
                } else if attempt == 1 && !timeout {
                    let before = saved.lock().unwrap().take().unwrap();
                    db.collection::<Document>("downstream_services")
                        .replace_one(doc! {"slug":engine::SERVICE_SLUG}, before)
                        .await
                        .unwrap();
                }
            })
        });
        let mut driver = start_driver(
            &f,
            row.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            workers::instance(),
        )
        .await;
        stop_driver(&mut driver).await;
        assert_eq!(visits.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(control.lookups.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
        let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.role == "assistant")
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].status, "completed");
        assert_eq!(driver.handoffs.try_recv().unwrap().2, replies[0].text);
        assert!(driver.handoffs.try_recv().is_err());
        assert_eq!(model.calls.lock().unwrap().len(), 1);
        assert!(f.server.received_requests().await.unwrap().is_empty());
        drop(model);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn recovered_post_turn_routing_preserves_each_event_destination_and_source_join() {
    let f = reviewed_window(true, true, &[]).await;
    let mut row = f.admitted.clone();
    let first = row
        .channel
        .clone()
        .or_else(|| row.reply_channel.clone())
        .or_else(|| row.active_turn.as_ref().unwrap().asked_from.clone())
        .expect("verified channel fixture has an admitted destination");
    let mut second = first.clone();
    second.partition = "synthetic-owner-chat-2".into();
    let mut third = first.clone();
    third.partition = "synthetic-owner-chat-3".into();
    let turn = row.active_turn.as_mut().unwrap();
    let mut a = turn.events[0].clone();
    a.reply_to = vec![first.clone(), second.clone()];
    a.source_event_ids = vec!["synthetic-source-a".into(), "synthetic-source-a2".into()];
    let mut b = a.clone();
    b.id = "synthetic-coalesced-b".into();
    b.reply_to = vec![third.clone()];
    b.source_event_ids = vec!["synthetic-source-b".into()];
    a.text = "Private event text must not enter the routing view".into();
    b.text = a.text.clone();
    turn.events = vec![a, b];
    let encoded = handoff::context(&row).unwrap();
    let restored: AssistantConversation = bson::from_document(encoded).unwrap();
    let after = restored.active_turn.as_ref().unwrap();
    let before = row.active_turn.as_ref().unwrap();
    assert_eq!(
        engine::answer_routing(&row, before),
        engine::answer_routing(&restored, after)
    );
    for destination in [&first, &second, &third] {
        assert_eq!(
            serde_json::to_value(
                crate::services::channel_supplemental_delivery::ResultSource::capture(
                    before,
                    destination
                )
            )
            .unwrap(),
            serde_json::to_value(
                crate::services::channel_supplemental_delivery::ResultSource::capture(
                    after,
                    destination
                )
            )
            .unwrap()
        );
    }
    assert!(
        after
            .events
            .iter()
            .all(|event| event.text.is_empty() && event.channel_message.is_none())
    );
    assert_eq!(
        after.events[0].source_event_ids,
        vec!["synthetic-source-a", "synthetic-source-a2"]
    );
    assert_eq!(after.events[1].reply_to, vec![third]);
    assert!(
        crate::services::execution_permission_channel::deliveries::owns_result(&restored, after)
    );
    assert_eq!(
        serde_json::to_value(&before.execution_task).unwrap(),
        serde_json::to_value(&after.execution_task).unwrap()
    );
    assert_eq!(f.model.calls.lock().unwrap().len(), 1);
    assert!(f.f.server.received_requests().await.unwrap().is_empty());
    drop(f.model);
    f.f.cleanup().await;
}

#[tokio::test]
async fn ordinary_checkpoint_writer_survives_predecessor_refusal_and_saves_current_window() {
    let (f, row) = assistant("ordinary_checkpoint_window_transition").await;
    let control = RetainedStreamControl::new(true);
    control
        .budget_after_text
        .store(true, std::sync::atomic::Ordering::SeqCst);
    *control.lookup_text.lock().unwrap() = Some("Recovered current B.".into());
    control.lookup_gate.add_permits(1);
    let model = controlled_model(&f, false, false, Some(control.clone())).await;
    let row = enroll_ordinary_owner(&f, &row).await;
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let arm = armed.clone();
    let ready = Arc::new(tokio::sync::Notify::new());
    let reached = ready.clone();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = release.clone();
    let before_write: Arc<
        dyn Fn(
                crate::models::assistant_conversation::StreamReply,
            ) -> futures::future::BoxFuture<'static, ()>
            + Send
            + Sync,
    > = Arc::new(move |reply| {
        let armed = arm.clone();
        let ready = reached.clone();
        let gate = gate.clone();
        Box::pin(async move {
            if armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                assert_eq!(
                    reply.text,
                    "Retained first fragment. Retained second fragment."
                );
                ready.notify_one();
                gate.acquire().await.unwrap().forget();
            }
        })
    });
    let mut driver = crate::services::assistant_stream_checkpoint::BEFORE_CHECKPOINT_WRITE
        .scope(
            before_write,
            start_driver(
                &f,
                row.clone(),
                noop(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                workers::instance(),
            ),
        )
        .await;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        control.started.notified(),
    )
    .await
    .unwrap();
    control.first.add_permits(1);
    checkpoint(&mut driver, true).await;
    let a = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
    let a_key = a
        .active_turn
        .as_ref()
        .unwrap()
        .reply
        .as_ref()
        .unwrap()
        .upstream
        .as_ref()
        .unwrap()
        .window_key
        .clone();
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    control.second.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(10), ready.notified())
        .await
        .unwrap();
    // Hold A's terminal frame until the actual checkpoint writer has selected
    // its second fragment. Only then can the normal continuation author B.
    control.finish.add_permits(1);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        control.started.notified(),
    )
    .await
    .unwrap();
    let b = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
    let b_key = b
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
    assert_ne!(a_key, b_key);
    // The actual original writer selected A after its first successful write.
    // B is now authoritative; that A CAS loses, but the writer must stay alive.
    release.add_permits(1);
    checkpoint(&mut driver, false).await;
    control
        .budget_after_text
        .store(false, std::sync::atomic::Ordering::SeqCst);
    control.first.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        loop {
            if driver.writes.recv().await == Some(true) {
                break;
            }
        }
    })
    .await
    .unwrap();
    let saved = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
    let reply = saved.active_turn.as_ref().unwrap().reply.as_ref().unwrap();
    assert_eq!(reply.upstream.as_ref().unwrap().window_key, b_key);
    assert_eq!(reply.window_key.as_deref(), Some(b_key.as_str()));
    assert!(
        reply
            .text
            .starts_with("Retained first fragment. Retained second fragment.\n\n")
    );
    control
        .disconnect_after_first
        .store(true, std::sync::atomic::Ordering::SeqCst);
    control.second.add_permits(1);
    stop_driver(&mut driver).await;
    assert_eq!(control.lookup_keys.lock().unwrap().as_slice(), &[b_key]);
    assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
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
        "Retained first fragment. Retained second fragment.\n\nRecovered current B."
    );
    assert_eq!(model.calls.lock().unwrap().len(), 2);
    assert!(f.server.received_requests().await.unwrap().is_empty());
    drop(model);
    f.cleanup().await;
}

#[tokio::test]
async fn ordinary_survivor_preserves_consumed_marker_and_live_historical_fallback() {
    for state in ["live", "historical_live", "consumed", "wrong_key"] {
        let (f, row) = assistant("ordinary_survivor_callback_lifecycle").await;
        let control = RetainedStreamControl::new(false);
        *control.script.lock().unwrap() = vec!["accepted_created"];
        control
            .script_start
            .store(1, std::sync::atomic::Ordering::SeqCst);
        *control.lookup_mode.lock().unwrap() = "unknown".into();
        control.lookup_gate.add_permits(1);
        let model = controlled_model(&f, false, false, Some(control.clone())).await;
        let row = enroll_ordinary_owner(&f, &row).await;
        let ready = Arc::new(tokio::sync::Notify::new());
        let reached = ready.clone();
        let card = Arc::new(Mutex::new(None::<String>));
        let captured = card.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
            let ready = reached.clone();
            let card = captured.clone();
            Box::pin(async move {
                let needs_card = card.lock().unwrap().is_none();
                if at == "before_http_lookup_catalog" && needs_card {
                    // Model-card evidence is a readable persisted older record;
                    // the card itself is created by the actual product service.
                    if state == "historical_live" {
                        // Reproduce the complete older layout and 35-minute
                        // lifetime with the actual pinned production writer.
                        db.collection::<Document>(
                            crate::services::assistant_service_execution::COLLECTION,
                        )
                        .delete_one(doc! {"conversation_id":&row.id,"kind":"model_attempt"})
                        .await
                        .unwrap();
                        crate::services::assistant_service_execution::legacy_callback_fixture::begin_model_attempt(&db,&engine::get(&db,&row.user_id,&row.id).await.unwrap()).await.unwrap();
                    }
                    let id = pending_model_card(&db, &row).await;
                    *card.lock().unwrap() = Some(id);
                    if state == "wrong_key" {
                        db.collection::<Document>(
                            crate::services::assistant_service_execution::COLLECTION,
                        )
                        .update_one(
                            doc! {"conversation_id":&row.id,"kind":"model_attempt"},
                            doc! {"$set":{"api_key_id":"foreign-callback-key"}},
                        )
                        .await
                        .unwrap();
                    }
                    if state != "consumed" {
                        ready.notify_one();
                        std::future::pending::<()>().await;
                    }
                }
                if at == "after_model_callback_finish" && state == "consumed" {
                    ready.notify_one();
                    std::future::pending::<()>().await;
                }
            })
        });
        let driver = start_driver(
            &f,
            row.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            workers::instance(),
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
            .await
            .unwrap();
        let current = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        let source = current
            .active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .as_ref()
            .unwrap();
        let marker_id = source.reply_id.clone();
        let markers = f
            .state
            .db
            .collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
        let before = markers
            .find_one(doc! {"_id":&marker_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.get_bool("active").unwrap(), state != "consumed");
        if state == "historical_live" {
            for field in ["generation", "window_key", "authority"] {
                assert!(!before.contains_key(field));
            }
        }
        assert!(
            restart::yield_on_shutdown(&f.state.db, &current, &workers::instance().id)
                .await
                .unwrap()
        );
        driver.task.abort();
        assert!(driver.task.await.unwrap_err().is_cancelled());
        let offered = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        let survivor = Box::leak(Box::new(
            crate::models::assistant_conversation::EngineWorkerInstance {
                id: Uuid::new_v4().to_string(),
                hostname: None,
            },
        ));
        let claimed = restart::claim(&f.state.db, &offered, survivor)
            .await
            .unwrap()
            .unwrap();
        let after = markers
            .find_one(doc! {"_id":&marker_id})
            .await
            .unwrap()
            .unwrap();
        if state == "consumed" || state == "wrong_key" {
            assert_eq!(before, after);
        } else {
            assert!(after.get_bool("active").unwrap());
            assert!(after.get_str("generation").is_ok());
        }
        control.lookup_gate.add_permits(1);
        let mut successor = start_driver(
            &f,
            claimed,
            noop(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            survivor,
        )
        .await;
        stop_driver(&mut successor).await;
        let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.role == "assistant")
            .collect();
        assert_eq!(replies.len(), 1);
        if state == "live" || state == "historical_live" {
            assert_eq!(replies[0].status, "completed");
            assert!(
                replies[0]
                    .text
                    .contains("Please review the confirmation card:")
            );
            assert!(
                !markers
                    .find_one(doc! {"_id":&marker_id})
                    .await
                    .unwrap()
                    .unwrap()
                    .get_bool("active")
                    .unwrap()
            );
        } else {
            assert_eq!(replies[0].status, "failed");
            assert!(
                !replies[0]
                    .text
                    .contains("Please review the confirmation card:")
            );
        }
        assert_eq!(successor.handoffs.try_recv().unwrap().2, replies[0].text);
        assert!(successor.handoffs.try_recv().is_err());
        let card_id = card.lock().unwrap().clone().unwrap();
        assert_eq!(
            f.state
                .db
                .collection::<Document>("assistant_acknowledgements")
                .find_one(doc! {"_id":card_id})
                .await
                .unwrap()
                .unwrap()
                .get_str("status")
                .unwrap(),
            "pending"
        );
        assert_eq!(model.calls.lock().unwrap().len(), 1);
        assert!(f.server.received_requests().await.unwrap().is_empty());
        drop(model);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn ordinary_background_downgrade_moves_callback_scope_to_absence() {
    for historical_callback in [false, true] {
        let (f, row) = assistant("ordinary_callback_downgrade").await;
        let control = RetainedStreamControl::new(false);
        *control.script.lock().unwrap() = vec!["background_disabled", "invalid_stream"];
        control
            .script_start
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let model = controlled_model(&f, false, false, Some(control.clone())).await;
        let row = enroll_ordinary_owner(&f, &row).await;
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = seen.clone();
        let card = Arc::new(Mutex::new(None::<String>));
        let recorded_card = card.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
            let seen = observed.clone();
            let card = recorded_card.clone();
            Box::pin(async move {
                if at == "before_background_downgrade" && historical_callback {
                    // Actual pinned older callback writer, before transfer.
                    // This is rolling compatibility, not a producer contract
                    // for a new HTTP callback on the repaired binary.
                    let id = pending_model_card(&db, &row).await;
                    *card.lock().unwrap() = Some(id);
                }
                if at != "before_model_callback_finish"
                    || seen.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                let current = engine::get(&db, &row.user_id, &row.id).await.unwrap();
                assert!(
                    current
                        .active_turn
                        .as_ref()
                        .unwrap()
                        .restart_admission
                        .is_none()
                );
                let marker = db
                    .collection::<Document>(
                        crate::services::assistant_service_execution::COLLECTION,
                    )
                    .find_one(doc! {"conversation_id":&row.id,"kind":"model_attempt","active":true})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    marker
                        .get("window_key")
                        .is_some_and(|value| matches!(value, bson::Bson::Null))
                );
                if historical_callback {
                    assert_eq!(
                        marker.get_str("refused_card_id").unwrap(),
                        card.lock().unwrap().as_deref().unwrap()
                    );
                } else {
                    assert!(!marker.contains_key("refused_card_id"));
                }
            })
        });
        let mut driver = start_driver(
            &f,
            row.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            workers::instance(),
        )
        .await;
        stop_driver(&mut driver).await;
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst));
        let replies: Vec<_> = engine::messages(&f.state.db, &f.owner, &row.id, 30, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.role == "assistant")
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].status,
            if historical_callback {
                "completed"
            } else {
                "failed"
            }
        );
        assert_eq!(
            replies[0]
                .text
                .contains("Please review the confirmation card:"),
            historical_callback,
        );
        let marker = f
            .state
            .db
            .collection::<Document>(crate::services::assistant_service_execution::COLLECTION)
            .find_one(doc! {"conversation_id":&row.id,"kind":"model_attempt"})
            .await
            .unwrap()
            .unwrap();
        assert!(!marker.get_bool("active").unwrap());
        let card = card.lock().unwrap().clone();
        if let Some(card) = card {
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>("assistant_acknowledgements")
                    .find_one(doc! {"_id":card})
                    .await
                    .unwrap()
                    .unwrap()
                    .get_str("status")
                    .unwrap(),
                "pending"
            );
        }
        assert_eq!(model.calls.lock().unwrap().len(), 2);
        assert_eq!(model.calls.lock().unwrap()[0]["background"], true);
        assert!(model.calls.lock().unwrap()[1]["background"].is_null());
        assert_eq!(control.lookups.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(control.cancels.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(driver.handoffs.try_recv().unwrap().2, replies[0].text);
        assert!(driver.handoffs.try_recv().is_err());
        assert!(f.server.received_requests().await.unwrap().is_empty());
        drop(model);
        f.cleanup().await;
    }
}

async fn invocation_pending() -> (
    Fixture,
    AssistantConversation,
    Model,
    ApprovalRequest,
    String,
) {
    let (mut f, initial) = assistant("invocation_retained_hook_ack").await;
    finish(&f, &initial, "Initial conversation setup complete").await;
    let request = engine::TurnRequest {
        conversation_id: Some(initial.id.clone()),
        text: TASK.into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let mut start = engine::TurnStart::from(&request);
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    start.execution_enrollment = true;
    let key = Uuid::new_v4().to_string();
    let admission = crate::services::assistant_invocation_service::admit(
        &f.state.db,
        &f.owner,
        &key,
        "fixture-request-digest",
        &start,
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let invocation = admission.invocation.id;
    let claim = admission.claim.unwrap();
    let row = claim.conversation;
    f.key = claim.credential.api_key_id;
    f.raw = claim.credential.raw_key.to_string();
    assert_eq!(
        row.active_turn.as_ref().unwrap().invocation_id.as_deref(),
        Some(invocation.as_str())
    );
    let _ = sheet(&f, 200).await;
    let model = model(&f, false).await;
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
    let resumed = event_turn(&f, &row).await;
    assert_eq!(
        resumed
            .active_turn
            .as_ref()
            .unwrap()
            .invocation_id
            .as_deref(),
        Some(invocation.as_str())
    );
    assert!(proposals::retained_turn(&resumed));
    (f, resumed, model, approved, invocation)
}

#[tokio::test]
async fn retained_invocation_handoff_requires_durable_hook_acknowledgement() {
    for lose_lease in [false, true] {
        let (f, row, model, approved, invocation) = invocation_pending().await;
        let ready = Arc::new(tokio::sync::Notify::new());
        let reached = ready.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let gate = release.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |_, _, at| {
            let ready = reached.clone();
            let release = gate.clone();
            Box::pin(async move {
                if at == "after_completion_handoff_claim" {
                    ready.notify_one();
                    release.acquire().await.unwrap().forget();
                }
            })
        });
        let driver = start_driver(
            &f,
            row.clone(),
            hook,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            workers::instance(),
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(15), ready.notified())
            .await
            .unwrap();
        let turn = &row.active_turn.as_ref().unwrap().turn_id;
        let invocation_turn = f
            .state
            .db
            .collection::<Document>(crate::models::assistant_invocation::TURNS)
            .find_one(doc! {"_id":turn,"invocation_id":&invocation})
            .await
            .unwrap()
            .unwrap();
        assert!(invocation_turn.get_bool("hooks_pending").unwrap());
        let message = invocation_turn
            .get_str("result_message_id")
            .unwrap()
            .to_owned();
        let actual = f
            .state
            .db
            .collection::<Document>("assistant_messages")
            .find_one(doc! {"_id":&message})
            .await
            .unwrap()
            .unwrap();
        let context = actual
            .get_document("retained_completion")
            .unwrap()
            .get_document("handoff")
            .unwrap()
            .get_document("context")
            .unwrap();
        assert_eq!(
            context
                .get_document("active_turn")
                .unwrap()
                .get_str("invocation_id")
                .unwrap(),
            invocation
        );
        driver.task.abort();
        assert!(driver.task.await.unwrap_err().is_cancelled());
        f.state.db.collection::<Document>("assistant_messages").update_one(doc! {"_id":&message},doc! {"$set":{"retained_completion.handoff.lease_until":bson::DateTime::from_millis(0),"retained_completion.handoff.available_at":bson::DateTime::from_millis(0)}}).await.unwrap();
        let failure = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let stolen = Arc::new(Mutex::new(None::<handoff::Pending>));
        let replacement = stolen.clone();
        let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, row, at| {
            let replacement = replacement.clone();
            let message = message.clone();
            Box::pin(async move {
                if lose_lease && at == "before_invocation_hooks_done" {
                    db.collection::<Document>("assistant_messages").update_one(doc! {"_id":&message},doc! {"$set":{"retained_completion.handoff.lease_until":bson::DateTime::from_millis(0),"retained_completion.handoff.available_at":bson::DateTime::from_millis(0)}}).await.unwrap();
                    let claimed = handoff::claim(
                        &db,
                        &row.user_id,
                        &row.id,
                        &row.active_turn.as_ref().unwrap().turn_id,
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    *replacement.lock().unwrap() = Some(claimed);
                }
            })
        });
        let (witness, mut invoked) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(
                witness,
                crate::services::assistant_invocation_service::FAIL_HOOK_ACK.scope(
                    failure.clone(),
                    proposals::RESUME_BOUNDARY.scope(
                        hook,
                        crate::handlers::assistant_team::recover_completion_handoffs(&f.state),
                    ),
                ),
            )
            .await
            .unwrap();
        assert!(!failure.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(invoked.try_recv().unwrap().1, *turn);
        assert!(invoked.try_recv().is_err());
        let pending = f
            .state
            .db
            .collection::<Document>("assistant_messages")
            .find_one(doc! {"_id":invocation_turn.get_str("result_message_id").unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert!(
            !pending
                .get_document("retained_completion")
                .unwrap()
                .get_document("handoff")
                .unwrap()
                .get_bool("done")
                .unwrap()
        );
        assert!(
            f.state
                .db
                .collection::<Document>(crate::models::assistant_invocation::TURNS)
                .find_one(doc! {"_id":turn})
                .await
                .unwrap()
                .unwrap()
                .get_bool("hooks_pending")
                .unwrap()
        );
        let successor = stolen.lock().unwrap().take();
        if let Some(successor) = successor {
            handoff::defer(&f.state.db, &successor).await.unwrap();
        }
        let (witness, mut retried) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::OWNER_AFTER_TURN
            .scope(witness, async {
                crate::handlers::assistant_team::recover_completion_handoffs(&f.state)
                    .await
                    .unwrap();
                crate::handlers::assistant_team::recover_completion_handoffs(&f.state)
                    .await
                    .unwrap();
            })
            .await;
        assert_eq!(retried.try_recv().unwrap().1, *turn);
        assert!(retried.try_recv().is_err());
        let invocation_turn = f
            .state
            .db
            .collection::<Document>(crate::models::assistant_invocation::TURNS)
            .find_one(doc! {"_id":turn})
            .await
            .unwrap()
            .unwrap();
        assert!(!invocation_turn.get_bool("hooks_pending").unwrap());
        let pending = f
            .state
            .db
            .collection::<Document>("assistant_messages")
            .find_one(doc! {"_id":invocation_turn.get_str("result_message_id").unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert!(
            pending
                .get_document("retained_completion")
                .unwrap()
                .get_document("handoff")
                .unwrap()
                .get_bool("done")
                .unwrap()
        );
        assert_eq!(model.calls.lock().unwrap().len(), 1);
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            proposals::proposal(&stored(&f, &approved.id).await)
                .unwrap()
                .state,
            "completed"
        );
        drop(model);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn committed_reclaimed_hook_preserves_coalesced_destination_source_associations() {
    for original_channel in [false, true] {
        let (f, row) = if original_channel {
            let (f, row, _) = channel_turn_transport("routing_reclaim_original", "direct").await;
            (f, row)
        } else {
            assistant("routing_reclaim_coalesced").await
        };
        set_task(&f, &row).await;
        let relay = if original_channel {
            Some(reply_transport(&f, &row).await.0)
        } else {
            None
        };
        let _ = sheet(&f, 200).await;
        let model = model(&f, false).await;
        run(&f, &row).await;
        let request = pending(&f, None).await;
        proposals::decide(
            &f.state,
            &f.owner,
            &request.id,
            &decision(&request, "operation"),
        )
        .await
        .unwrap();
        let mut admitted = event_turn(&f, &row).await;
        let task = admitted
            .active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .clone();
        let mut expected = Vec::new();
        let mut events = Vec::new();
        for number in [1, 2] {
            let source = format!("internal-followed-source-{number}");
            let origin = crate::models::assistant_conversation::ChannelOrigin {
                org_execution: None,
                native_event_id: Some(source.clone()),
                thread: Some(Box::new(
                    crate::models::channel_thread_follow::ThreadTurnBinding {
                        sender_kind: None,
                        child_id: format!("internal-child-{number}"),
                        source_message_id: source.clone(),
                        sender_id: f.owner.clone(),
                        guest: false,
                        revision: 1,
                        generation: 1,
                        channel_generation: 1,
                        agent_id: row.agent_id.clone().unwrap(),
                        queued: true,
                    },
                )),
                nyxbot_channel_id: format!("internal-destination-{number}"),
                partition: format!("internal-partition-{number}"),
                platform: "telegram".into(),
            };
            let mut event = crate::services::assistant_team_service::event(
                "message",
                format!("PRIVATE_ROUTING_EVENT_{number}"),
                None,
            );
            event.reply_to = vec![origin.clone()];
            event.source_event_ids = vec![source];
            event.execution_task = task.clone();
            events.push(event);
            expected.push(origin);
        }
        // Constructor-level routing records on a genuinely admitted decision
        // turn. These internal destinations are not channel-admission or send
        // authority; the regression exercises their actual committed projection
        // and reclaimed hook, without inventing external source capabilities.
        let turn = admitted.active_turn.as_mut().unwrap();
        turn.events.extend(events);
        turn.also_deliver = expected.clone();
        f.state.db.collection::<Document>("assistant_conversations")
            .update_one(
                engine::WorkerFence::capture(&admitted).unwrap().filter(),
                doc! {"$set":{"active_turn":bson::to_bson(admitted.active_turn.as_ref().unwrap()).unwrap()}},
            )
            .await
            .unwrap();
        let admitted = engine::get(&f.state.db, &f.owner, &row.id).await.unwrap();
        let turn = admitted.active_turn.as_ref().unwrap();
        assert!(
            turn.events
                .iter()
                .any(|event| event.reply_to.contains(&expected[0]))
        );
        assert!(
            turn.events
                .iter()
                .any(|event| event.reply_to.contains(&expected[1]))
        );
        let before: Vec<_> = expected
            .iter()
            .map(|origin| {
                serde_json::to_value(
                    crate::services::channel_supplemental_delivery::ResultSource::capture(
                        turn, origin,
                    ),
                )
                .unwrap()
            })
            .collect();
        let message = turn.restart_admission.as_ref().map_or_else(
            || Uuid::new_v4().to_string(),
            |source| source.reply_id.clone(),
        );
        engine::finish_turn(
            &f.state.db,
            &admitted,
            &admitted.credential_api_key_id,
            &message,
            &engine::TurnResult {
                text: "Internal routing fixture receipt.".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        )
        .await
        .unwrap();
        let raw = f
            .state
            .db
            .collection::<Document>("assistant_messages")
            .find_one(doc! {"_id":&message})
            .await
            .unwrap()
            .unwrap();
        let saved = raw
            .get_document("retained_completion")
            .unwrap()
            .get_document("handoff")
            .unwrap()
            .get_document("context")
            .unwrap();
        assert!(!saved.to_string().contains("PRIVATE_ROUTING_EVENT"));
        let saved: AssistantConversation = bson::from_document(saved.clone()).unwrap();
        let saved_turn = saved.active_turn.as_ref().unwrap();
        assert!(
            saved_turn
                .events
                .iter()
                .all(|event| event.text.is_empty() && event.channel_message.is_none())
        );
        for (index, origin) in expected.iter().enumerate() {
            assert_eq!(
                serde_json::to_value(
                    crate::services::channel_supplemental_delivery::ResultSource::capture(
                        saved_turn, origin
                    )
                )
                .unwrap(),
                before[index]
            );
        }
        let (witness, mut routed) = tokio::sync::mpsc::unbounded_channel();
        crate::handlers::assistant_team::AFTER_TURN_ROUTING
            .scope(
                witness,
                crate::handlers::assistant_team::recover_completion_handoffs(&f.state),
            )
            .await
            .unwrap();
        let (actual_turn, dedicated, selected) = routed.try_recv().unwrap();
        assert_eq!(actual_turn, turn.turn_id);
        assert_eq!(dedicated, original_channel);
        assert!(routed.try_recv().is_err());
        if original_channel {
            assert!(selected.is_empty());
            assert!(
                crate::services::execution_permission_channel::deliveries::owns_result(
                    &saved, saved_turn
                )
            );
            let source = turn
                .execution_task
                .as_ref()
                .unwrap()
                .channel_source
                .as_ref()
                .unwrap();
            let result = f
                .state
                .db
                .collection::<Document>(
                    crate::models::execution_permission_channel::COLLECTION_NAME,
                )
                .find_one(doc! {"message_id":&message})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                result
                    .get_document("task")
                    .unwrap()
                    .get_document("channel_source")
                    .unwrap()
                    .get_str("event_id")
                    .unwrap(),
                source.event_id
            );
        } else {
            for (index, origin) in expected.iter().enumerate() {
                assert_eq!(
                    selected
                        .iter()
                        .filter(|(destination, _)| destination == origin)
                        .count(),
                    1
                );
                assert_eq!(
                    selected
                        .iter()
                        .find(|(destination, _)| destination == origin)
                        .unwrap()
                        .1,
                    before[index]
                );
            }
        }
        let history = owner_history(&f, &row.id).await;
        let reply = history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|reply| reply["id"] == message)
            .unwrap();
        assert_eq!(reply["text"], "Internal routing fixture receipt.");
        assert!(!reply.to_string().contains("PRIVATE_ROUTING_EVENT"));
        assert_eq!(model.calls.lock().unwrap().len(), 1);
        assert!(f.server.received_requests().await.unwrap().is_empty());
        drop(relay);
        drop(model);
        f.cleanup().await;
    }
}

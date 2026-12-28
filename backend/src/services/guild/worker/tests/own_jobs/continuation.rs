use super::*;
use crate::services::security_readiness_service as readiness;

const TOOL: &str = "nyxid__guild_ask_person";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pause {
    Before,
    After,
    Restart,
    Cancel,
    Two,
    Uncertain,
    LateReceipt,
    Stopped,
    Revoked,
    RevokedAtRead,
    RevokedAfterAnswer,
    Approval,
}

async fn poll(state: &AppState, id: &str) {
    state
        .db
        .collection::<Document>(WATCHES)
        .update_one(doc! {"_id":id}, doc! {"$currentDate":{"poll_at":true}})
        .await
        .unwrap();
    Box::pin(async_operations::sweep(state)).await.unwrap();
}

async fn receipt(
    state: &AppState,
    watch: &crate::models::async_service_operation::AsyncServiceOperation,
) {
    let response = mcp::tool_response(200, Some("application/json"), br#"{"id":"candidate"}"#);
    let outcome = Ok(mcp::McpToolExecutionOutcome::Response(response));
    Box::pin(watches::submitted(state, watch, &outcome))
        .await
        .unwrap();
}

async fn scenario(case: Pause) {
    let (state, owner, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let mock = Box::pin(service_fixture(db, &owner, Case::Answer)).await;
    let agent = stub.agent.lock().unwrap().clone();
    db.collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&agent},
            doc! {"$set":{"kind":"specialist","name":"atlas","grants.service_ids":["first"]}},
        )
        .await
        .unwrap();
    *stub.coordinator.lock().unwrap() = Some(id("agt"));
    let (row, chat, workspace) = Box::pin(rounds::coordinator_chat(&state)).await;
    let thread = engine::get(db, &owner, &chat.conversation_id)
        .await
        .unwrap();
    let ops = db.collection::<Document>(WATCHES);
    if case == Pause::Approval {
        modes::mode(db, &agent, "ask_every_time").await;
    }
    let primary = Box::pin(submit(&state, &thread, "candidate")).await;
    let mut ids = vec![primary.clone()];
    if case == Pause::Two {
        Mock::given(method("GET"))
            .and(path("/jobs/second"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"done"})))
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/jobs/second/result"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"artifact":"second-57"})))
            .mount(&mock)
            .await;
        ids.push(Box::pin(submit(&state, &thread, "second")).await);
    }
    let reservation = if matches!(case, Pause::LateReceipt | Pause::Cancel | Pause::Uncertain) {
        let mut fields = doc! {"state":"submitting","operation_id":null};
        if case == Pause::Uncertain {
            fields.extend(doc! {"execution_binding":null,"contract_binding":null});
        }
        Some(
            db.collection::<crate::models::async_service_operation::AsyncServiceOperation>(WATCHES)
                .find_one_and_update(doc! {"_id":&primary}, doc! {"$set":fields})
                .return_document(mongodb::options::ReturnDocument::After)
                .await
                .unwrap()
                .unwrap(),
        )
    } else {
        None
    };
    if case == Pause::LateReceipt {
        let pending = reservation.as_ref().unwrap();
        // The original response cannot revive a cancelling or expired submission.
        for (phase, deadline) in [
            ("cancelling", DateTime::from_chrono(pending.deadline)),
            ("submitting", DateTime::from_millis(1)),
        ] {
            ops.update_one(
                doc! {"_id":&primary},
                doc! {"$set":{"state":phase,"deadline":deadline}},
            )
            .await
            .unwrap();
            Box::pin(receipt(&state, pending)).await;
            assert_eq!(
                ops.count_documents(doc! {"_id":&primary,"state":phase,"operation_id":null})
                    .await
                    .unwrap(),
                1
            );
        }
        ops.update_one(
            doc! {"_id":&primary},
            doc! {"$set":{"deadline":DateTime::from_chrono(pending.deadline)}},
        )
        .await
        .unwrap();
    }
    let card = if case == Pause::Approval {
        Some(Box::pin(modes::ask(&state, &thread)).await)
    } else {
        let args = json!({"workspace":workspace,"text":"Which branch?"});
        let (data, error) = Box::pin(execute_tool(&state, &chat, TOOL, &args)).await;
        assert!(!error && data["pending"] == true, "{data}");
        None
    };
    let current = if case == Pause::Restart {
        // Lose the model worker after the durable question, before settlement.
        jobs(db)
            .update_one(
                store::local(&row),
                doc! {"$currentDate":{"lease_until":true,"due_at":true}},
            )
            .await
            .unwrap();
        let recovered = acquire(&state).await;
        assert!(recovered.epoch > row.epoch);
        recovered
    } else {
        modes::finish_model(db, &thread, "Waiting for a decision.").await;
        store::owned(db, &row).await.unwrap()
    };
    Box::pin(remote::settle(
        &state,
        db,
        &current,
        Some(authorization::WAIT),
    ))
    .await
    .unwrap();
    let waiting = jobs(db)
        .find_one(doc! {"_id":&row.id,"phase":"waiting","active":false})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.service_jobs.len(), ids.len());
    let mut item = work();
    item["status"] = json!("waiting");
    item["waiting_for"] = stub.finishes.lock().unwrap()[0].1["until"].clone();
    *stub.returned.lock().unwrap() = Some(item);
    Box::pin(views(&state, &waiting, true)).await;
    let driver = Driver::default();
    if case == Pause::Cancel {
        let mut canceled = work();
        canceled["status"] = json!("canceled");
        push(
            &state,
            3,
            "work_item.moved",
            json!({"work_item":canceled,"from":"waiting","cause":"cancel"}),
        )
        .await;
        Box::pin(views(&state, &waiting, false)).await;
        let cleanup = acquire(&state).await;
        assert!(cleanup.revoked);
        Box::pin(authorization::resume(&state, db, &cleanup))
            .await
            .unwrap();
        Box::pin(receipt(&state, reservation.as_ref().unwrap())).await;
        Box::pin(poll(&state, &primary)).await;
        assert_eq!(
            ops.count_documents(doc! {"_id":&primary,"state":"cancelled"})
                .await
                .unwrap(),
            1
        );
        assert!(mock.received_requests().await.unwrap().is_empty());
    } else {
        if case == Pause::Approval {
            // An authorization wait on the same item can belong to a later run.
            let mut other = stub.returned.lock().unwrap().clone().unwrap();
            other["fence"] = json!(2);
            let parked = stub.returned.lock().unwrap().replace(other);
            Box::pin(poll(&state, &primary)).await;
            assert!(mock.received_requests().await.unwrap().is_empty());
            *stub.returned.lock().unwrap() = parked;
        }
        let open = matches!(case, Pause::After | Pause::Two | Pause::RevokedAfterAnswer);
        let stale = if case == Pause::After {
            // A local lease must not suffice for polling a remote wait.
            let mut foreign = work();
            foreign["status"] = json!("waiting");
            foreign["waiting_for"] = json!({"type":"asks","ask_ids":[format!("ask_{:026}", 2)]});
            let parked = stub.returned.lock().unwrap().replace(foreign);
            Box::pin(poll(&state, &primary)).await;
            assert!(mock.received_requests().await.unwrap().is_empty());
            *stub.returned.lock().unwrap() = parked;
            ops.update_one(
                doc! {"_id":&primary},
                doc! {"$currentDate":{"poll_at":true}},
            )
            .await
            .unwrap();
            let expired = watches::claim(db).await.unwrap().unwrap();
            ops.update_one(
                doc! {"_id":&primary},
                doc! {"$set":{"lease_until":DateTime::from_millis(1)}},
            )
            .await
            .unwrap();
            // A delayed poll cannot win even before the next worker claims.
            watches::ready(db, &expired, None, "operation_failed", None)
                .await
                .unwrap();
            assert_eq!(
                ops.count_documents(doc! {"_id":&primary,"state":"waiting"})
                    .await
                    .unwrap(),
                1
            );
            // CMA observations must respect the same expired workspace lease.
            let mut stale = expired;
            stale.contract.presentation =
                Some(crate::models::async_service_operation::CmaOperationKind::Response);
            stale.cma = crate::services::cma_operation::metadata(&stale.contract, &json!({}));
            Box::pin(crate::services::cma_operation::record_observation(
                &state,
                &stale,
                &json!({"status":"completed"}),
            ))
            .await
            .unwrap();
            assert_eq!(
                ops.count_documents(doc! {"_id":&primary,"cma":null})
                    .await
                    .unwrap(),
                1
            );
            let old = watches::claim(db).await.unwrap().unwrap();
            let key = crate::services::key_service::get_api_key(
                db,
                &owner,
                &thread.credential_api_key_id,
            )
            .await
            .unwrap();
            assert!(
                Box::pin(acks::workspace_watch_chat(db, &key, &old))
                    .await
                    .is_err()
            );
            Some(old)
        } else {
            None
        };
        if !matches!(case, Pause::After | Pause::RevokedAfterAnswer) {
            Box::pin(poll(&state, &primary)).await;
            if case == Pause::LateReceipt {
                assert_eq!(
                    ops.count_documents(doc! {"_id":&primary,"reason":"submission_uncertain"})
                        .await
                        .unwrap(),
                    1
                );
                Box::pin(receipt(&state, reservation.as_ref().unwrap())).await;
                Box::pin(poll(&state, &primary)).await;
            }
            Box::pin(views(&state, &waiting, open)).await;
            assert!(store::acquire(db, &row.runtime_id).await.unwrap().is_none());
        }
        if case == Pause::Revoked {
            db.collection::<Document>("assistant_agents")
                .update_one(doc! {"_id":&agent}, doc! {"$set":{"grants.service_ids":[]}})
                .await
                .unwrap();
        }
        if case == Pause::Two {
            stub.discussion.items.lock().unwrap().push(discussion::note(
                &row.item,
                1,
                "Updated while the question was open",
            ));
        }
        if let Some(card) = card {
            Box::pin(acks::decide(db, &owner, &thread.id, &card.id, true))
                .await
                .unwrap();
            Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                .await
                .unwrap();
        } else {
            questions::answer(&stub);
        }
        if case == Pause::Restart {
            // An earlier worker may have parked without recording the IDs.
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$unset":{"service_jobs":1}})
                .await
                .unwrap();
        }
        *stub.returned.lock().unwrap() = None;
        reoffer(&state, &stub, 5, 2).await;
        let offer = acquire(&state).await;
        if case == Pause::Restart {
            let older = readiness::overlapping_test_replica(db).await;
            readiness::remove_test_replica_capability(
                db,
                &older,
                guild::JOB_CONTINUATION_READINESS,
            )
            .await;
            // Use an independent task outside TEST_READY, like a second worker.
            let candidate = offer.clone();
            let other = db.clone();
            assert!(matches!(
                tokio::spawn(async move { store::reserve(&other, &candidate).await })
                    .await
                    .unwrap(),
                Err(AppError::SecurityReadinessUnavailable)
            ));
            assert_eq!(stub.claims.lock().unwrap().len(), 1);
            assert_eq!(store::owned(db, &offer).await.unwrap().phase, "offered");
            db.collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
                .delete_one(doc! {"_id":&older.id})
                .await
                .unwrap();
        }
        let reserved = store::reserve(db, &offer).await.unwrap().unwrap();
        let directory = Directory::connect(&state).await.ok().unwrap();
        let claim = remote::claim(&state, db, &reserved, &directory)
            .await
            .unwrap()
            .unwrap();
        let next = recovery::prepare(db, &claim).await.unwrap();
        if case == Pause::Stopped {
            let mut work = json!({});
            stub.stopped.store(true, SeqCst);
            assert!(matches!(
                Box::pin(service_jobs::briefing(&state, db, &next, &mut work)).await,
                Err(AppError::Internal(_))
            ));
            assert!(store::owned(db, &next).await.unwrap().reason.is_none());
            stub.stopped.store(false, SeqCst);
            stub.switch_off_now.store(true, SeqCst);
            assert!(matches!(
                Box::pin(service_jobs::briefing(&state, db, &next, &mut work)).await,
                Err(AppError::AssistantTurnRequired)
            ));
            assert_eq!(
                store::owned(db, &next).await.unwrap().reason.as_deref(),
                Some("agent_stopped")
            );
            assert!(work.get("open_service_jobs").is_none());
            server.abort();
            db.drop().await.unwrap();
            return;
        }
        if case == Pause::Before {
            // Never stage a result or reference for a different recipient.
            for field in [
                "item",
                "agent_id",
                "user_id",
                "conversation_id",
                "workspace",
                "runtime",
                "remote",
                "generation",
                "fence",
            ] {
                let mut wrong = next.clone();
                match field {
                    "item" => wrong.item = format!("wrk_{:026}", 2),
                    "agent_id" => wrong.agent_id = Uuid::new_v4().to_string(),
                    "user_id" => wrong.user_id = Uuid::new_v4().to_string(),
                    "workspace" => wrong.workspace_id = format!("wsp_{:026}", 2),
                    "runtime" => wrong.runtime_id = format!("rtm_{:026}", 2),
                    "remote" => wrong.remote_id = format!("agt_{:026}", 2),
                    "generation" => wrong.generation += 1,
                    "fence" => wrong.fence = row.fence,
                    _ => wrong.conversation_id = Some(Uuid::new_v4().to_string()),
                }
                let mut work = json!({});
                assert!(
                    Box::pin(service_jobs::briefing(&state, db, &wrong, &mut work))
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(work.get("open_service_jobs").is_none());
            }
        }
        let lease = remote::Session::resume(&state, db, &next)
            .await
            .unwrap()
            .unwrap();
        let (resumed, continued) = Box::pin(start(&state, &driver, &next, &lease)).await;
        assert_eq!(resumed.service_jobs.len(), usize::from(open));
        let consumed = jobs(db)
            .find_one(doc! {"_id":&row.id,"reason":"continued"})
            .await
            .unwrap()
            .unwrap();
        assert!(consumed.service_jobs.is_empty());
        if let Some(stale) = stale {
            assert!(!watches::owns_lease(db, &stale).await.unwrap());
            watches::ready(db, &stale, None, "operation_failed", None)
                .await
                .unwrap();
            assert!(
                ops.find_one(
                    doc! {"_id":&primary,"state":"waiting","workspace_run_id":&resumed.id}
                )
                .await
                .unwrap()
                .is_some()
            );
        }
        assert_eq!(thread.id, continued.id);
        assert_eq!(
            thread.credential_api_key_id,
            continued.credential_api_key_id
        );
        assert_ne!(row.id, resumed.id);
        assert_eq!(
            ops.count_documents(doc! {"_id":{"$in":&ids},"workspace_run_id":&resumed.id,
            "turn_id":&row.turn_id,"api_key_id":&thread.credential_api_key_id})
                .await
                .unwrap(),
            ids.len() as u64
        );
        let briefing = driver.reports.lock().unwrap()[0].clone();
        if case != Pause::Approval {
            assert_eq!(briefing.matches("Use branch docs/export.").count(), 1);
        }
        if case == Pause::Two {
            assert_eq!(
                briefing
                    .matches("Updated while the question was open")
                    .count(),
                1
            );
            stub.discussion.items.lock().unwrap().push(discussion::note(
                &row.item,
                2,
                "Updated while the second job was running",
            ));
        }
        if case == Pause::Before {
            let mut wrong = continued.clone();
            wrong.credential_api_key_id = Uuid::new_v4().to_string();
            assert!(watches::input_context(&state, &wrong).await.is_err());
            stub.viewer.store(true, SeqCst);
            assert!(watches::input_context(&state, &continued).await.is_err());
            stub.viewer.store(false, SeqCst);
        }
        if case == Pause::RevokedAtRead {
            db.collection::<Document>("user_services")
                .update_one(doc! {"_id":"first"}, doc! {"$set":{"is_active":false}})
                .await
                .unwrap();
        }
        if case == Pause::Uncertain {
            // Admission already owns the outcome. Never reopen the job.
            Box::pin(receipt(&state, reservation.as_ref().unwrap())).await;
        }
        let context = watches::input_context(&state, &continued).await.unwrap();
        assert!(continued.pending_events.is_empty());
        if !matches!(case, Pause::After | Pause::RevokedAfterAnswer) {
            let expected = match case {
                Pause::Uncertain => "submission_uncertain",
                Pause::Revoked | Pause::RevokedAtRead => "authority_lost",
                _ => "candidate-42",
            };
            assert_eq!(context.matches(expected).count(), 1, "missing {expected}");
            if matches!(case, Pause::Revoked | Pause::RevokedAtRead) {
                assert!(!context.contains("candidate"));
            }
        }
        response(db, &continued).await;
        let last = if open {
            assert!(
                briefing.contains("Do not submit")
                    && briefing.contains(if case == Pause::Two {
                        "second"
                    } else {
                        "candidate"
                    })
            );
            modes::finish_model(db, &continued, BLOCK).await;
            let mut wait = Box::pin(park(&state, &resumed, &lease, &driver)).await;
            Box::pin(poll(&state, ids.last().unwrap())).await;
            if case == Pause::RevokedAfterAnswer {
                db.collection::<Document>("assistant_agents")
                    .update_one(doc! {"_id":&agent}, doc! {"$set":{"grants.service_ids":[]}})
                    .await
                    .unwrap();
            }
            let Step::Start(current) = wait.check(&state, db).await.unwrap() else {
                panic!("lost job result")
            };
            assert!(
                Box::pin(requester::resume(&state, db, &current, &driver, None))
                    .await
                    .unwrap()
            );
            let last = engine::get(db, &owner, &thread.id).await.unwrap();
            let context = watches::input_context(&state, &last).await.unwrap();
            if case == Pause::RevokedAfterAnswer {
                assert!(context.contains("authority_lost"));
                assert!(!context.contains("candidate"));
            } else if case == Pause::Two {
                assert!(!context.contains("candidate-42"));
                assert_eq!(context.matches("second-57").count(), 1);
                let reports = driver.reports.lock().unwrap();
                let final_input = reports.last().unwrap();
                assert!(!final_input.contains("Updated while the question was open"));
                assert_eq!(
                    final_input
                        .matches("Updated while the second job was running")
                        .count(),
                    1
                );
            } else {
                assert_eq!(context.matches("candidate-42").count(), 1);
            }
            response(db, &last).await;
            last
        } else {
            continued
        };
        Box::pin(finish_values(&state, &resumed, &last, "Done".into())).await;
        assert_eq!(
            ops.count_documents(doc! {"state":"delivered","result_encrypted":null})
                .await
                .unwrap(),
            ids.len() as u64
        );
        let requests = mock.received_requests().await.unwrap();
        assert!(requests.iter().all(|r| r.method == "GET"));
        assert_eq!(
            requests.len(),
            if case == Pause::Uncertain {
                0
            } else {
                2 * ids.len()
            }
        );
        assert_eq!(stub.finishes.lock().unwrap().len(), 2);
    }
    readiness::stop_test_replica(db).await;
    server.abort();
    db.drop().await.unwrap();
}

async fn run_case(case: Pause) {
    registration::TEST_READY
        .scope((), Box::pin(scenario(case)))
        .await;
}

#[tokio::test]
async fn result_before_person_answers() {
    run_case(Pause::Before).await
}
#[tokio::test]
async fn result_after_person_answers() {
    run_case(Pause::After).await
}
#[tokio::test]
async fn restart_with_question_and_job() {
    run_case(Pause::Restart).await
}
#[tokio::test]
async fn cancel_during_question_retires_job() {
    run_case(Pause::Cancel).await
}
#[tokio::test]
async fn two_jobs_finish_on_opposite_sides_of_answer() {
    run_case(Pause::Two).await
}
#[tokio::test]
async fn uncertain_submit_is_never_replayed() {
    run_case(Pause::Uncertain).await
}
#[tokio::test]
async fn late_submit_receipt_resolves_uncertainty_before_admission() {
    run_case(Pause::LateReceipt).await
}
#[tokio::test]
async fn stopped_workspace_defers_but_switched_off_agent_releases_the_claim() {
    run_case(Pause::Stopped).await
}
#[tokio::test]
async fn disconnected_service_after_admission_hides_body_and_identifiers() {
    run_case(Pause::RevokedAtRead).await
}
#[tokio::test]
async fn revoked_service_after_answer_cannot_deliver_to_synthesis() {
    run_case(Pause::RevokedAfterAnswer).await
}
#[tokio::test]
async fn revoked_service_hides_saved_result() {
    run_case(Pause::Revoked).await
}
#[tokio::test]
async fn approval_checkpoint_also_keeps_job() {
    run_case(Pause::Approval).await
}

#[tokio::test]
async fn old_replica_blocks_only_questions_with_jobs() {
    let (state, stub, server, row, chat, workspace, _mock) = registration::TEST_READY
        .scope((),Box::pin(async {
            let (state, owner, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let mock = Box::pin(service_fixture(db,&owner,Case::Answer)).await;
            let agent = stub.agent.lock().unwrap().clone();
            db.collection::<Document>("assistant_agents").update_one(doc!{"_id":&agent},
                doc!{"$set":{"kind":"specialist","name":"atlas","grants.service_ids":["first"]}}).await.unwrap();
            *stub.coordinator.lock().unwrap() = Some(id("agt"));
            let (row, chat, workspace) = Box::pin(rounds::coordinator_chat(&state)).await;
            let thread = engine::get(db,&owner,&chat.conversation_id).await.unwrap();
            Box::pin(submit(&state,&thread,"candidate")).await;
            (state,stub,server,row,chat,workspace,mock)
        })).await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::JOB_CONTINUATION_READINESS).await;
    question::ready(db).await.unwrap();
    assert!(matches!(
        service_jobs::require_support(db, &row).await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    let args = json!({"workspace":workspace,"text":"Which branch?"});
    assert!(Box::pin(execute_tool(&state, &chat, TOOL, &args)).await.1);
    assert!(!store::owned(db, &row).await.unwrap().question_pending);
    assert!(stub.messages.lock().unwrap().is_empty());
    db.collection::<Document>(WATCHES)
        .update_one(
            doc! {"workspace_run_id":&row.id},
            doc! {"$set":{"state":"cancelled"}},
        )
        .await
        .unwrap();
    service_jobs::require_support(db, &row).await.unwrap();
    let (data, error) = Box::pin(execute_tool(&state, &chat, TOOL, &args)).await;
    assert!(!error && data["pending"] == true, "{data}");
    readiness::stop_test_replica(db).await;
    server.abort();
    db.drop().await.unwrap();
}

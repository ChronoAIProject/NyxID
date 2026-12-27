use super::*;
use crate::handlers::assistant_team::execute_tool;
use crate::models::guild_link::{self, Link};

pub(super) fn part(n: usize) -> requester::create::Request {
    requester::create::Request {
        workspace: None,
        reviewer: None,
        max_revisions: None,
        expected_values: vec![],
        operation: Uuid::new_v4(),
        target: format!("agt_{:026}", 2).try_into().unwrap(),
        title: format!("Part {n}"),
        goal: format!("Complete step {n}"),
        criteria: vec![],
        coordination: false,
    }
}

async fn refused(state: &AppState, thread: &AssistantConversation, retry_last: bool) {
    let chat = acks::chat_for_conversation(&state.db, thread)
        .await
        .unwrap()
        .unwrap();
    let (list, error) = Box::pin(execute_tool(
        state,
        &chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error);
    let args = json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),
        "title":"Another part","goal":"Repeat the review"});
    if retry_last {
        let mut retry = args.clone();
        retry["title"] = json!("Part 16");
        retry["goal"] = json!("Complete step 16");
        let (receipt, error) = Box::pin(execute_tool(
            state,
            &chat,
            "nyxid__guild_create_work",
            &retry,
        ))
        .await;
        assert!(!error && receipt["pending"] == true, "{receipt}");
    }
    let (reply, error) = Box::pin(execute_tool(
        state,
        &chat,
        "nyxid__guild_create_work",
        &args,
    ))
    .await;
    assert!(
        error && reply.to_string().contains("cannot give out more parts"),
        "{reply}"
    );
    assert!(!reply.to_string().contains("Omit the agent"));
}

#[tokio::test]
async fn workspace_seventeenth_part_gets_a_clear_refusal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, _, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (_, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                for n in 1..=16 {
                    Box::pin(requester::create::reserve(&state, &thread, part(n)))
                        .await
                        .unwrap();
                }
                assert!(
                    requester::create::part_notice(db, &held, 1)
                        .await
                        .unwrap()
                        .is_some()
                );
                refused(&state, &thread, true).await;
                assert_eq!(
                    db.collection::<Link>(guild_link::COLLECTION_NAME)
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    16
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_old_worker_cannot_take_a_later_round_after_drain() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                jobs(db)
                    .update_one(
                        store::local(&row),
                        doc! {"$set":{"round":2,"has_children":true}},
                    )
                    .await
                    .unwrap();
                modes::finish_model(db, &thread, "Waiting for review").await;
                let waiting = store::owned(db, &row).await.unwrap();
                store::renew(db, &waiting).await.unwrap();
                defer(db, &waiting, Duration::ZERO).await.unwrap();
                // Exact acquisition predicate of a replica with a two-round limit.
                let old = || {
                    doc! {"runtime_id":&held.runtime_id,"due_at":{"$lte":DateTime::now()},
                    "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}}
                };
                assert!(jobs(db).find_one(old()).await.unwrap().is_none());
                let next = acquire(&state).await;
                assert_eq!(next.round, 2);
                assert_eq!(next.run_id, held.run_id);
                assert!(next.reason.is_none() && next.has_children);
                assert!(
                    remote::Session::resume(&state, db, &next)
                        .await
                        .unwrap()
                        .is_some()
                );
                // A process exit loses the local lease while the claim stays live.
                jobs(db)
                    .update_one(
                        store::local(&next),
                        doc! {"$currentDate":{"lease_until":true,"synthesis_due_at":true}},
                    )
                    .await
                    .unwrap();
                assert!(jobs(db).find_one(old()).await.unwrap().is_none());
                assert_eq!(acquire(&state).await.epoch, next.epoch + 1);
                assert!(stub.finishes.lock().unwrap().is_empty());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

async fn successive_parts(count: usize, switch_off: bool) {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    let (held, session) = ready(&state).await;
    let driver = Driver::default();
    let (mut row, mut thread) = start(&state, &driver, &held, &session).await;
    for n in 1..=count {
        response(db, &thread).await;
        let link = Box::pin(requester::create::reserve(&state, &thread, part(n)))
            .await
            .unwrap_or_else(|e| panic!("part {n} refused: {e:?}"));
        let next = requester::acquire(db, &held.runtime_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.id, link);
        Box::pin(requester::drive(&state, db, next, &driver)).await;
        modes::finish_model(db, &thread, "Waiting for this part").await;
        let mut draft = store::owned(db, &row).await.unwrap();
        let child = db
            .collection::<Link>(guild_link::COLLECTION_NAME)
            .find_one(doc! {"_id":&link})
            .await
            .unwrap()
            .unwrap();
        let mut w = stub
            .stored
            .lock()
            .unwrap()
            .values()
            .find(|w| w["creator_ref"] == child.creator_ref)
            .unwrap()
            .clone();
        let summary = format!("Result of step {n}");
        w["revision"] = json!(3);
        w["status"] = json!("completed");
        w["result"] = json!({"summary":summary});
        stub.ask_data.lock().unwrap().insert(
            format!(
                "/v1/workspaces/{}/work-items/{}",
                id("wsp"),
                child.item.unwrap()
            ),
            w.clone(),
        );
        stub.switch_off_now.store(switch_off, SeqCst);
        push(
            &state,
            n as u64 + 1,
            "work_item.moved",
            json!({"work_item":w,"from":"working","cause":"submit"}),
        )
        .await;
        if switch_off {
            use super::super::parents::{Step, Wait};
            let mut wait = Wait::new(&draft, Some(session.clone()));
            let next = requester::acquire(db, &held.runtime_id)
                .await
                .unwrap()
                .unwrap();
            Box::pin(requester::drive(&state, db, next, &driver)).await;
            assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
            assert_eq!(driver.starts.load(SeqCst), n);
            assert!(stub.finishes.lock().unwrap().is_empty());
            // Advance the delivery sweep without waiting on a wall clock.
            let result=db.collection::<Document>(guild_link::COLLECTION_NAME)
                .update_one(doc!{"_id":&link,"phase":"linked","pending.0.kind":"terminal","due_at":{"$type":"date"}},
                    doc!{"$set":{"due_at":DateTime::from_millis(0)}}).await.unwrap();
            assert_eq!(result.matched_count, 1);
            stub.switch_off_now.store(false, SeqCst);
        }
        for _ in 0..2 {
            let Some(next) = requester::acquire(db, &held.runtime_id).await.unwrap() else {
                break;
            };
            Box::pin(requester::drive(&state, db, next, &driver)).await;
        }
        if switch_off {
            use super::super::parents::{Step, Wait};
            let mut wait = Wait::new(&draft, Some(session.clone()));
            // Also cover a stop after the part receipt and before admission.
            stub.switch_off_now.store(true, SeqCst);
            assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
            let still = store::owned(db, &draft).await.unwrap();
            assert!(still.synthesis_wait.is_none() && still.reason.is_none());
            assert_eq!(still.admitted_at, row.admitted_at);
            assert_eq!(still.repeats, 0);
            assert_eq!(still.run_id, held.run_id);
            assert_eq!(still.fence, held.fence);
            stub.switch_off_now.store(false, SeqCst);
            assert!(matches!(
                wait.check(&state, db).await.unwrap(),
                Step::Start(_)
            ));
        }
        if n == 3 {
            defer(db, &draft, Duration::ZERO).await.unwrap();
            draft = acquire(&state).await;
            assert!(
                remote::Session::resume(&state, db, &draft)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        assert!(
            Box::pin(requester::resume(&state, db, &draft, &driver, None))
                .await
                .unwrap()
        );
        assert!(
            driver
                .reports
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .contains(&summary)
        );
        row = store::owned(db, &draft).await.unwrap();
        thread = engine::get(db, &row.user_id, &thread.id).await.unwrap();
        assert_eq!(row.round, n as i32);
        assert_eq!(row.admitted_at, draft.admitted_at);
        if n == 2 {
            store::renew(db, &row).await.unwrap();
            assert!(
                jobs(db)
                    .find_one(doc! {"_id":&row.id,"due_at":null,
                    "synthesis_due_at":{"$type":"date"}})
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }
    response(db, &thread).await;
    if count == 12 {
        assert!(
            thread
                .active_turn
                .as_ref()
                .unwrap()
                .note
                .as_deref()
                .is_some_and(|s| s.contains("Finish with the results you have"))
        );
        refused(&state, &thread, false).await;
        let chat = acks::chat_for_conversation(db, &thread)
            .await
            .unwrap()
            .unwrap();
        let (list, error) = Box::pin(execute_tool(
            &state,
            &chat,
            "nyxid__guild_list_workspaces",
            &json!({}),
        ))
        .await;
        assert!(!error);
        let args = json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),"text":"Another review?","wait":true});
        let (reply, error) =
            Box::pin(execute_tool(&state, &chat, "nyxid__guild_ask_agent", &args)).await;
        assert!(
            error && reply.to_string().contains("wait for an answer"),
            "{reply}"
        );
    }
    modes::finish_model(db, &thread, "Reviewed and complete").await;
    let done = store::owned(db, &row).await.unwrap();
    remote::settle(&state, db, &done, None).await.unwrap();
    assert_eq!(stub.claims.lock().unwrap().len(), 1);
    assert_eq!(stub.created.lock().unwrap().len(), count);
    assert_eq!(
        stub.finishes.lock().unwrap()[0].1["result"]["summary"],
        "Reviewed and complete"
    );
    assert_eq!(driver.starts.load(SeqCst), count + 1);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_coordinator_completes_five_successive_parts() {
    registration::TEST_READY
        .scope((), Box::pin(successive_parts(5, false)))
        .await
}

#[tokio::test]
async fn workspace_last_round_refuses_more_parts_and_blocking_questions() {
    registration::TEST_READY
        .scope((), Box::pin(successive_parts(12, false)))
        .await
}

#[tokio::test]
async fn switched_off_parent_keeps_the_claim_and_resumes_with_each_part_once() {
    registration::TEST_READY
        .scope((), Box::pin(successive_parts(2, true)))
        .await
}

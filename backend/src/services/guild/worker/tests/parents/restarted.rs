mod ordering;
use super::*;
use crate::handlers::assistant_team::execute_tool;

struct Goal {
    state: AppState,
    stub: Arc<Remote>,
    driver: Driver,
    run: Run,
    session: remote::Session,
}

async fn goal(count: usize, check: impl AsyncFnOnce(&Goal)) {
    with_owner(count, false, check).await;
}

async fn with_owner(count: usize, org: bool, check: impl AsyncFnOnce(&Goal)) {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = if org {
                    organization::fixture().await
                } else {
                    guild::sync::tests::fixture().await
                };
                let db = &state.db;
                if org {
                    db.collection::<Document>(guild_share::COLLECTION_NAME)
                        .update_one(
                            doc! {"status":"active"},
                            doc! {"$set":{"organization.mode":"autopilot"}},
                        )
                        .await
                        .unwrap();
                }
                let driver = Driver::default();
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &driver, &held, &session).await;
                response(db, &thread).await;
                for n in 1..=count {
                    Box::pin(requester::create::reserve(&state, &thread, rounds::part(n)))
                        .await
                        .unwrap();
                }
                modes::finish_model(db, &thread, "Waiting").await;
                let run = store::owned(db, &row).await.unwrap();
                let g = Goal {
                    state,
                    stub,
                    driver,
                    run,
                    session,
                };
                g.drain().await;
                Box::pin(check(&g)).await;
                server.abort();
                g.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

impl Goal {
    async fn drain(&self) {
        let db = &self.state.db;
        while let Some(row) = requester::acquire(db, &self.run.runtime_id).await.unwrap() {
            Box::pin(requester::drive(&self.state, db, row, &self.driver)).await;
        }
    }

    async fn link(&self, n: usize) -> Link {
        self.state
            .db
            .collection::<Link>(guild_link::COLLECTION_NAME)
            .find_one(doc! {"parent.run":&self.run.id, "item":format!("wrk_{n:026}")})
            .await
            .unwrap()
            .unwrap()
    }

    fn snapshot(&self, n: usize, revision: i64, status: &str) -> Value {
        let item = format!("wrk_{n:026}");
        let mut w = self
            .stub
            .stored
            .lock()
            .unwrap()
            .values()
            .find(|w| w["id"] == item)
            .unwrap()
            .clone();
        w["revision"] = json!(revision);
        w["status"] = json!(status);
        w["result"] = json!({"summary":format!("Result {n}")});
        self.stub.ask_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/work-items/{item}", self.run.workspace_id),
            w.clone(),
        );
        json!({"work_item":w,"from":if status=="queued" {"failed"} else {"working"},"cause":"submit"})
    }

    async fn moved(&self, n: usize, seq: u64, revision: i64, status: &str) {
        push(
            &self.state,
            seq,
            "work_item.moved",
            self.snapshot(n, revision, status),
        )
        .await;
    }

    async fn fail(&self) {
        self.moved(2, 11, 3, "failed").await;
        self.drain().await;
        assert!(self.link(2).await.terminal);
    }

    async fn resume(&self, corrected: bool) -> bool {
        let db = &self.state.db;
        let row = store::owned(db, &self.run).await.unwrap();
        if corrected {
            guidance(&self.state).await;
        }
        let correction = input::correction(db, &row, &self.session, &mut vec![])
            .await
            .unwrap();
        assert_eq!(correction.is_some(), corrected);
        Box::pin(requester::resume(
            &self.state,
            db,
            &row,
            &self.driver,
            correction,
        ))
        .await
        .unwrap()
    }

    async fn thread(&self) -> AssistantConversation {
        engine::get(
            &self.state.db,
            &self.run.user_id,
            self.run.conversation_id.as_ref().unwrap(),
        )
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn pending_failure_is_replaced_before_delivery() {
    goal(1, async |g| {
        g.moved(2, 11, 3, "failed").await;
        g.moved(2, 12, 4, "queued").await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        let link = g.link(2).await;
        assert_eq!(link.pending.first().and_then(|p| p.status.as_deref()), None);
        assert!(g.resume(false).await);
        assert!(g.driver.reports.lock().unwrap()[1].contains("Result 2"));
    })
    .await;
}

#[tokio::test]
async fn consumed_failure_returns_in_the_current_wait() {
    goal(2, async |g| {
        g.fail().await;
        assert!(g.resume(true).await);
        assert!(g.driver.reports.lock().unwrap()[1].contains("failed"));
        let thread = g.thread().await;
        response(&g.state.db, &thread).await;
        modes::finish_model(&g.state.db, &thread, "Still waiting").await;
        let prior = store::owned(&g.state.db, &g.run).await.unwrap();
        g.moved(2, 12, 4, "queued").await;
        g.moved(2, 13, 5, "completed").await;
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        // Admission on another replica still has the earlier run snapshot.
        let stale = Driver::default();
        assert!(matches!(
            Box::pin(requester::resume(
                &g.state,
                &g.state.db,
                &prior,
                &stale,
                None
            ))
            .await,
            Err(AppError::AssistantTurnActive)
        ));
        assert_eq!(stale.starts.load(SeqCst), 0);
        assert!(g.resume(false).await);
        let reports = g.driver.reports.lock().unwrap();
        assert!(reports[2].contains("Result 3"));
        assert_eq!(reports[2].matches("Result 2").count(), 1);
    })
    .await;
}

#[tokio::test]
async fn organization_wait_tracks_reopened_parts_and_counts_each_end_once() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, _, server) = organization::fixture().await;
                let db = &state.db;
                let (row, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &row, &session).await;
                response(db, &thread).await;
                refresh::complete(db, &thread).await;
                let ids: Vec<_> = [2, 3].map(|n| format!("wrk_{n:026}")).into();
                let old = DateTime::from_millis(1);
                let mut row = change(
                    db,
                    &store::owned(db, &row).await.unwrap(),
                    doc! {"open_children":&ids,"open_revisions":[[&ids[0],1_i64],[&ids[1],1_i64]],
                    "finish_attempt":1,"delivery_wait_at":old},
                )
                .await
                .unwrap();
                let moved = async |seq: u64, n: usize, status: &str| {
                    let mut w = work();
                    w["id"] = json!(ids[n]);
                    w["parent_id"] = json!(row.item);
                    w["depth"] = json!(1);
                    w["revision"] = json!(seq);
                    w["status"] = json!(status);
                    push(
                        &state,
                        seq,
                        "work_item.moved",
                        json!({"work_item":w,"from":"working","cause":"submit"}),
                    )
                    .await;
                };
                moved(11, 0, "failed").await;
                assert!(!remote::children_closed(db, &row, &session).await.unwrap());
                assert!(
                    store::owned(db, &row)
                        .await
                        .unwrap()
                        .delivery_wait_at
                        .is_none()
                );
                let current = change(db, &row, doc! {"delivery_wait_at":old})
                    .await
                    .unwrap();
                assert!(
                    !remote::children_closed(db, &current, &session)
                        .await
                        .unwrap()
                );
                assert_eq!(
                    store::owned(db, &current).await.unwrap().delivery_wait_at,
                    Some(old)
                );
                moved(12, 0, "queued").await;
                moved(13, 1, "completed").await;
                assert!(
                    !remote::children_closed(db, &current, &session)
                        .await
                        .unwrap(),
                    "the first part is open again"
                );
                moved(14, 0, "completed").await;
                row = store::owned(db, &row).await.unwrap();
                assert!(remote::children_closed(db, &row, &session).await.unwrap());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn running_parent_receives_messages_and_lists_the_part_again() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let thread = g.thread().await;
        let db = &g.state.db;
        response(db, &thread).await;
        g.moved(2, 12, 4, "queued").await;
        let child = g.link(2).await;
        g.stub.addressed.store(true, SeqCst);
        push(
            &g.state,
            13,
            "guidance.sent",
            json!({"id":id("gdn"),"work_item_id":child.item,
            "to":id("agt"),"state":"pending","creator_ref":child.creator_ref}),
        )
        .await;
        assert!(g.link(2).await.pending.iter().any(|p| p.kind == "message"));
        let chat = acks::chat_for_conversation(db, &thread)
            .await
            .unwrap()
            .unwrap();
        let (list, error) = Box::pin(execute_tool(
            &g.state,
            &chat,
            "nyxid__guild_list_workspaces",
            &json!({}),
        ))
        .await;
        assert!(!error);
        let (contacts, error) = Box::pin(execute_tool(
            &g.state,
            &chat,
            "nyxid__guild_list_contacts",
            &json!({"workspace":list["workspaces"][0]["workspace"]}),
        ))
        .await;
        assert!(!error);
        assert!(
            contacts["contacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["relationship"] == "delegated_part")
        );
        assert_eq!(g.driver.starts.load(SeqCst), 2);
        assert!(store::owned(db, &g.run).await.unwrap().has_children);
        modes::finish_model(db, &thread, "Waiting again").await;
        g.moved(2, 14, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        let reports = g.driver.reports.lock().unwrap();
        assert!(reports[2].contains("Result 2") && reports[2].contains("Additional data"));
    })
    .await;
}

#[tokio::test]
async fn missing_restart_push_leaves_a_durable_delivery() {
    goal(1, async |g| {
        g.fail().await;
        g.snapshot(2, 4, "queued");
        assert!(!g.resume(false).await);
        // A different replica takes over with only the stored work. The
        // next end was already seen while the first mark still stood.
        g.snapshot(2, 5, "completed");
        let db = &g.state.db;
        let job = requester::acquire(db, &g.run.runtime_id)
            .await
            .unwrap()
            .expect("no durable delivery");
        Box::pin(requester::drive(&g.state, db, job, &g.driver)).await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert!(g.driver.reports.lock().unwrap()[1].contains("Result 2"));
    })
    .await;
}

#[tokio::test]
async fn duplicate_and_late_ends_cannot_undo_either_restart() {
    goal(1, async |g| {
        g.fail().await;
        let old = g.snapshot(2, 3, "failed");
        g.moved(2, 13, 4, "queued").await;
        push(&g.state, 11, "work_item.moved", old.clone()).await;
        push(&g.state, 12, "work_item.moved", old.clone()).await;
        g.drain().await;
        assert!(!g.link(2).await.terminal);
        g.moved(2, 14, 5, "failed").await;
        g.drain().await;
        assert!(g.link(2).await.terminal);
        g.moved(2, 15, 6, "queued").await;
        push(&g.state, 16, "work_item.moved", old).await;
        g.drain().await;
        assert!(!g.link(2).await.terminal);
        g.moved(2, 17, 7, "completed").await;
        g.drain().await;
        assert_eq!(g.link(2).await.revision, 7);
        assert!(g.resume(false).await);
    })
    .await;
}

#[tokio::test]
async fn concurrent_restart_and_end_keep_the_newer_revision() {
    goal(1, async |g| {
        g.fail().await;
        let queued = g.snapshot(2, 4, "queued");
        let completed = g.snapshot(2, 5, "completed");
        tokio::join!(
            push(&g.state, 12, "work_item.moved", queued),
            push(&g.state, 13, "work_item.moved", completed)
        );
        g.drain().await;
        assert_eq!(g.link(2).await.revision, 5);
        assert!(g.resume(false).await);
    })
    .await;
}

#[tokio::test]
async fn leased_failure_cannot_close_a_restarted_part() {
    goal(1, async |g| {
        g.moved(2, 11, 3, "failed").await;
        let db = &g.state.db;
        let job = requester::acquire(db, &g.run.runtime_id)
            .await
            .unwrap()
            .unwrap();
        g.moved(2, 12, 4, "queued").await;
        Box::pin(requester::drive(&g.state, db, job, &g.driver)).await;
        g.drain().await;
        let open = g.link(2).await;
        assert!(!open.terminal && open.pending.is_empty());
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
    })
    .await;
}

#[tokio::test]
async fn legacy_terminal_receipt_is_retired_on_restart() {
    goal(1, async |g| {
        g.fail().await;
        let row = g.link(2).await;
        let old = guild::routing::digest(&format!("{}:{}:terminal", row.id, row.item.unwrap()));
        g.state
            .db
            .collection::<Link>(guild_link::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&row.id},
                doc! {"$set":{"consumed":[&old]},"$unset":{"revision":1}},
            )
            .await
            .unwrap();
        g.moved(2, 12, 4, "queued").await;
        let open = g.link(2).await;
        assert!(!open.terminal && !open.consumed.contains(&old));
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
    })
    .await;
}

#[tokio::test]
async fn delivery_retires_an_older_end_when_the_open_move_is_late() {
    goal(1, async |g| {
        g.moved(2, 11, 3, "failed").await;
        g.snapshot(2, 4, "queued");
        g.drain().await;
        let open = g.link(2).await;
        assert!(!open.terminal && open.pending.is_empty());
        assert_eq!(open.revision, 4);
        g.moved(2, 12, 5, "failed").await;
        g.drain().await;
        g.snapshot(2, 6, "queued");
        assert!(!g.resume(false).await);
        g.drain().await;
        let open = g.link(2).await;
        assert!(!open.terminal && open.pending.is_empty());
        assert_eq!(open.revision, 6);
        g.moved(2, 13, 7, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
    })
    .await;
}

#[tokio::test]
async fn a_restart_preserves_the_sealed_submission_and_cannot_revive_an_ended_goal() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let db = &g.state.db;
        let thread = g.thread().await;
        response(db, &thread).await;
        refresh::complete(db, &thread).await;
        g.stub.finish_unavailable.store(true, SeqCst);
        let draft = store::owned(db, &g.run).await.unwrap();
        Box::pin(remote::settle(&g.state, db, &draft, None))
            .await
            .unwrap();
        g.moved(2, 12, 4, "queued").await;
        jobs(db)
            .update_one(
                doc! {"_id":&draft.id},
                doc! {"$currentDate":{"due_at":true}},
            )
            .await
            .unwrap();
        let next = acquire(&g.state).await;
        assert_eq!(next.phase, "finishing");
        assert!(!next.has_children && next.sealed.is_some());
        Box::pin(remote::finish(&g.state, db, &next)).await.unwrap();
        g.moved(2, 13, 5, "failed").await;
        g.moved(2, 14, 6, "queued").await;
        let link = g.link(2).await;
        assert_eq!(link.phase, "ended");
        assert!(link.pending.is_empty());
        assert_eq!(g.driver.starts.load(SeqCst), 2);
        let submissions = g.stub.finishes.lock().unwrap();
        assert_eq!(submissions.len(), 2);
        assert!(submissions[0] == submissions[1]);
    })
    .await;
}

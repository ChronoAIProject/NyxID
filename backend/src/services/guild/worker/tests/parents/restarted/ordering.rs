mod repairs;
use super::*;

impl Goal {
    async fn finish(&self) -> Run {
        let db = &self.state.db;
        modes::finish_model(db, &self.thread().await, "Draft").await;
        store::owned(db, &self.run).await.unwrap()
    }

    async fn message(&self, seq: u64) {
        let part = self.link(2).await;
        self.stub.addressed.store(true, SeqCst);
        push(
            &self.state,
            seq,
            "guidance.sent",
            json!({"id":id("gdn"),"work_item_id":part.item,
            "to":id("agt"),"state":"pending","creator_ref":part.creator_ref}),
        )
        .await;
    }

    fn presentations(&self, n: usize) -> usize {
        let result = format!("Result {n}");
        self.driver
            .reports
            .lock()
            .unwrap()
            .iter()
            .chain(self.driver.guidance.lock().unwrap().iter())
            .map(|text| text.matches(&result).count())
            .sum()
    }

    async fn pause(&self) {
        let db = &self.state.db;
        let thread = self.thread().await;
        response(db, &thread).await;
        modes::mode(db, &self.run.agent_id, "nyxmode").await;
        *self.stub.coordinator.lock().unwrap() = Some(id("agt"));
        let chat = acks::chat_for_conversation(db, &thread)
            .await
            .unwrap()
            .unwrap();
        let (list, error) = Box::pin(execute_tool(
            &self.state,
            &chat,
            "nyxid__guild_list_workspaces",
            &json!({}),
        ))
        .await;
        assert!(!error);
        let (reply, error) = Box::pin(execute_tool(
            &self.state,
            &chat,
            "nyxid__guild_ask_person",
            &json!({"workspace":list["workspaces"][0]["workspace"],"text":"Which branch?"}),
        ))
        .await;
        assert!(!error && reply["pending"] == true);
        modes::finish_model(db, &thread, "I need one detail.").await;
        let current = store::owned(db, &self.run).await.unwrap();
        self.stub.early_answer.store(true, SeqCst);
        Box::pin(remote::settle(
            &self.state,
            db,
            &current,
            Some(authorization::WAIT),
        ))
        .await
        .unwrap();
    }

    async fn continue_question(&self) -> (Run, remote::Session) {
        let db = &self.state.db;
        reoffer(&self.state, &self.stub, 25, 2).await;
        let reserved = store::reserve(db, &acquire(&self.state).await)
            .await
            .unwrap()
            .unwrap();
        let directory = Directory::connect(&self.state).await.ok().unwrap();
        let claim = remote::claim(&self.state, db, &reserved, &directory)
            .await
            .unwrap()
            .unwrap();
        let next = recovery::prepare(db, &claim).await.unwrap();
        assert_eq!(next.resumed_question, Some(id("ask")));
        let lease = remote::Session::resume(&self.state, db, &next)
            .await
            .unwrap()
            .unwrap();
        let (row, _) = Box::pin(start(&self.state, &self.driver, &next, &lease)).await;
        (row, lease)
    }
}

#[tokio::test]
async fn organization_rejoins_under_the_current_key() {
    with_owner(1, true, async |g| {
        g.fail().await;
        let old = g.link(2).await.credential_id;
        assert!(g.resume(false).await);
        let thread = g.thread().await;
        assert!(old != thread.credential_api_key_id);
        g.moved(2, 12, 4, "queued").await;
        assert!(
            g.link(2).await.credential_id == thread.credential_api_key_id,
            "reopened link still uses the retired key"
        );
        g.finish().await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
    })
    .await;
}

#[tokio::test]
async fn deferred_message_behind_steering_leaves_the_end_due() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let db = &g.state.db;
        let thread = g.thread().await;
        response(db, &thread).await;
        g.moved(2, 12, 4, "working").await;
        // Recover a reservation after losing the dispatch reply.
        let mut row = requester::acquire(db, &g.run.runtime_id)
            .await
            .unwrap()
            .unwrap();
        let turn = &thread.active_turn.as_ref().unwrap().turn_id;
        row = db
            .collection::<Link>(guild_link::COLLECTION_NAME)
            .find_one_and_update(
                doc! {"_id":&row.id,"pending.0.kind":"update"},
                doc! {"$set":{"pending.0.turn":turn,"pending.0.steering":true}},
            )
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .unwrap()
            .unwrap();
        g.message(13).await;
        g.moved(2, 14, 5, "completed").await;
        Box::pin(requester::drive(&g.state, db, row, &g.driver)).await;
        g.finish().await;
        g.drain().await;
        assert!(g.link(2).await.terminal, "deferred message hid the end");
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
        assert!(g.driver.reports.lock().unwrap()[2].contains("Additional data"));
    })
    .await;
}

#[tokio::test]
async fn a_refused_message_reservation_yields_to_the_end() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        g.finish().await;
        g.moved(2,12,4,"queued").await;
        g.drain().await;
        g.message(13).await;
        let db=&g.state.db;
        let part=g.link(2).await;
        assert_eq!(part.pending[0].kind,"message");
        // The reservation survived the worker, but the ledger records a
        // definite refusal. The message must return to the synthesis batch.
        db.collection::<Link>(guild_link::COLLECTION_NAME).update_one(
            doc!{"_id":&part.id},doc!{"$set":{"pending.0.turn":"prior","pending.0.steering":true}}
        ).await.unwrap();
        db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME).insert_one(
            doc!{"_id":Uuid::new_v4().to_string(),"user_id":&part.user_id,"conversation_id":&part.conversation_id,
                "turn_id":"prior","steering":{"client_request_id":format!("guild-{}",part.pending[0].receipt),"outcome":"refused"}}
        ).await.unwrap();
        g.moved(2,14,5,"completed").await;
        g.drain().await;
        assert!(g.link(2).await.terminal);
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2),1);
        assert!(g.driver.reports.lock().unwrap()[2].contains("Additional data"));
    }).await;
}

#[tokio::test]
async fn refused_submission_requires_an_end_above_the_list_revision() {
    goal(0, async |g| {
        let db = &g.state.db;
        let mut w = work();
        w["id"] = json!(format!("wrk_{:026}", 2));
        w["parent_id"] = json!(g.run.item);
        w["depth"] = json!(1);
        w["revision"] = json!(3);
        w["status"] = json!("failed");
        push(
            &g.state,
            11,
            "work_item.moved",
            json!({"work_item":w,"from":"working","cause":"submit"}),
        )
        .await;
        w["revision"] = json!(4);
        w["status"] = json!("queued");
        g.stub.ask_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/work-items/parts", g.run.workspace_id),
            json!({"items":[w]}),
        );
        g.stub.open_children.store(true, SeqCst);
        Box::pin(remote::settle(&g.state, db, &g.run, None))
            .await
            .unwrap();
        let mut row = acquire(&g.state).await;
        for _ in 0..=limits::OPEN_CHILDREN_ATTEMPTS {
            assert!(
                !remote::children_closed(db, &row, &g.session).await.unwrap(),
                "failure 3 satisfied open 4"
            );
            row = store::owned(db, &row).await.unwrap();
            assert_eq!(row.finish_attempt, 1);
            assert!(row.reason.is_none());
        }
        assert_eq!(g.stub.lists.load(SeqCst), 2);
        w["revision"] = json!(5);
        w["status"] = json!("completed");
        push(
            &g.state,
            13,
            "work_item.moved",
            json!({"work_item":w,"from":"working","cause":"submit"}),
        )
        .await;
        assert!(remote::children_closed(db, &row, &g.session).await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn admission_remembers_the_live_end_before_late_moves() {
    goal(1, async |g| {
        g.fail().await;
        let restart = g.snapshot(2, 4, "queued");
        let end = g.snapshot(2, 6, "completed");
        assert!(g.resume(false).await);
        push(&g.state, 12, "work_item.moved", restart).await;
        push(&g.state, 13, "work_item.moved", end).await;
        let row = g.finish().await;
        g.drain().await;
        if row.has_children {
            assert!(g.resume(false).await);
        }
        assert_eq!(g.presentations(2), 1);
        assert_eq!(g.link(2).await.revision, 6);
    })
    .await;
}

#[tokio::test]
async fn applied_steering_counts_as_the_presentation() {
    goal(2, async |g| {
        g.fail().await;
        assert!(g.resume(true).await);
        response(&g.state.db, &g.thread().await).await;
        g.moved(2, 12, 4, "queued").await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert_eq!(g.presentations(2), 1, "expected a live steering dispatch");
        g.finish().await;
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
        assert_eq!(g.presentations(3), 1);
    })
    .await;
}

#[tokio::test]
async fn reopening_wins_before_the_submission_is_sealed() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let draft = g.finish().await;
        assert!(!draft.has_children);
        g.moved(2, 12, 4, "queued").await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        Box::pin(remote::settle(&g.state, &g.state.db, &draft, None))
            .await
            .unwrap();
        assert!(
            g.stub.finishes.lock().unwrap().is_empty(),
            "submitted the old answer"
        );
        let current = acquire(&g.state).await;
        assert!(current.has_children);
        assert!(
            Box::pin(requester::resume(
                &g.state,
                &g.state.db,
                &current,
                &g.driver,
                None
            ))
            .await
            .unwrap()
        );
        assert_eq!(g.presentations(2), 1);
    })
    .await;
}

#[tokio::test]
async fn a_question_checkpoint_transfers_the_reopened_part() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        g.pause().await;
        g.moved(2, 12, 4, "queued").await;
        let (next, lease) = g.continue_question().await;
        assert!(next.has_children, "the continuation lost the reopened part");
        let db = &g.state.db;
        modes::finish_model(db, &g.thread().await, "Waiting").await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        let row = store::owned(db, &next).await.unwrap();
        assert!(
            Box::pin(requester::resume(&g.state, db, &row, &g.driver, None))
                .await
                .unwrap()
        );
        assert_eq!(g.presentations(2), 1);
        drop(lease);
    })
    .await;
}

#[tokio::test]
async fn earlier_round_is_recovered_after_an_old_reader_acknowledged_both_moves() {
    goal(2, async |g| {
        g.fail().await;
        assert!(g.resume(true).await);
        g.finish().await;
        let db = &g.state.db;
        let links = db.collection::<Document>(guild_link::COLLECTION_NAME);
        let filter = doc! {"_id":g.link(2).await.id};
        links
            .update_one(filter, doc! {"$unset":{"presented_revision":1}})
            .await
            .unwrap();
        overlapping(db).await;
        let state = g.state.clone();
        let restart = g.snapshot(2, 4, "queued");
        let end = g.snapshot(2, 5, "completed");
        // Both receipts commit under the old protocol. Replaying them after
        // upgrade cannot repair the link, so the next live read must do it.
        let delayed = [restart.clone(), end.clone()];
        tokio::spawn(async move {
            for (seq, event) in [12, 13].into_iter().zip(delayed) {
                push(&state, seq, "work_item.moved", event).await;
            }
        })
        .await
        .unwrap();
        readiness::stop_test_replica(db).await;
        assert_eq!(g.link(2).await.revision, 3);
        push(&g.state, 12, "work_item.moved", restart).await;
        push(&g.state, 13, "work_item.moved", end).await;
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
        assert_eq!(g.presentations(3), 1);
    })
    .await;
}

#[tokio::test]
async fn stored_recheck_cannot_block_an_older_delivery_worker() {
    goal(1, async |g| {
        g.fail().await;
        g.snapshot(2, 4, "queued");
        assert!(!g.resume(false).await);
        let row = g.link(2).await;
        assert!(
            row.pending.iter().all(|p| p.kind != "terminal"),
            "old worker defers an unmatched terminal forever"
        );
        // Drive the saved update with the mixed-fleet reader.
        overlapping(&g.state.db).await;
        let state = g.state.clone();
        tokio::spawn(async move {
            let row = requester::acquire(&state.db, &state.guild.as_ref().unwrap().runtime_id)
                .await
                .unwrap()
                .unwrap();
            Box::pin(requester::drive(&state, &state.db, row, &Driver::default())).await;
        })
        .await
        .unwrap();
        readiness::stop_test_replica(&g.state.db).await;
        assert!(g.link(2).await.pending.is_empty());
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
    })
    .await;
}

async fn overlapping(db: &Database) {
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::PART_REVISIONS_READINESS).await;
}

#[tokio::test]
async fn mixed_fleet_keeps_the_original_end() {
    goal(1, async |g| {
        g.fail().await;
        let db = &g.state.db;
        overlapping(db).await;
        // Use a separate task outside the fixture's readiness override.
        let state = g.state.clone();
        let restart = g.snapshot(2, 4, "queued");
        tokio::spawn(async move { push(&state, 12, "work_item.moved", restart).await })
            .await
            .unwrap();
        readiness::stop_test_replica(db).await;
        assert!(g.link(2).await.terminal, "restart enabled during overlap");
    })
    .await;
}

#[tokio::test]
async fn delivery_progress_cannot_extend_the_absolute_deadline() {
    with_owner(0, true, async |g| {
        let db = &g.state.db;
        g.stub.open_children.store(true, SeqCst);
        let before = database_time(db).await;
        Box::pin(remote::settle(&g.state, db, &g.run, None))
            .await
            .unwrap();
        let row = acquire(&g.state).await;
        let end = row.delivery_deadline.unwrap().to_chrono() - limits::CHILD_WAIT;
        assert!((before.to_chrono()..=database_time(db).await.to_chrono()).contains(&end));
        let row = change(
            db,
            &row,
            doc! {"delivery_deadline":DateTime::from_millis(1),"delivery_wait_at":null},
        )
        .await
        .unwrap();
        assert_eq!(expired(&row), Some("delivery_timeout"));
    })
    .await;
}

#[tokio::test]
async fn a_refused_seal_takes_over_a_return_that_arrived_during_replay() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let draft = g.finish().await;
        let db = &g.state.db;
        g.stub.finish_unavailable.store(true, SeqCst);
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
        let sealed = acquire(&g.state).await;
        assert!(!sealed.has_children && sealed.sealed.is_some());
        g.stub.open_children.store(true, SeqCst);
        Box::pin(remote::finish(&g.state, db, &sealed))
            .await
            .unwrap();
        let next = acquire(&g.state).await;
        assert!(next.has_children && next.sealed.is_none());
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(
            Box::pin(requester::resume(&g.state, db, &next, &g.driver, None))
                .await
                .unwrap()
        );
        assert_eq!(g.presentations(2), 1);
    })
    .await;
}

#[tokio::test]
async fn the_list_can_reopen_a_local_part_before_any_push() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let draft = g.finish().await;
        let db = &g.state.db;
        g.stub.open_children.store(true, SeqCst);
        let w = g.snapshot(2, 4, "queued");
        g.stub.ask_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/work-items/parts", g.run.workspace_id),
            json!({"items":[w["work_item"]]}),
        );
        Box::pin(remote::settle(&g.state, db, &draft, None))
            .await
            .unwrap();
        let next = acquire(&g.state).await;
        assert!(
            !remote::children_closed(db, &next, &g.session)
                .await
                .unwrap()
        );
        let part = g.link(2).await;
        assert_eq!(part.revision, 4);
        assert!(!part.terminal);
        let row = store::owned(db, &next).await.unwrap();
        assert!(row.has_children);
        // The durable recheck also finds the later end without its push.
        g.snapshot(2, 5, "completed");
        g.drain().await;
        assert!(
            Box::pin(requester::resume(&g.state, db, &row, &g.driver, None))
                .await
                .unwrap()
        );
        assert_eq!(g.presentations(2), 1);
        modes::finish_model(db, &g.thread().await, "Final").await;
        let completed = store::owned(db, &row).await.unwrap();
        assert!(
            remote::children_closed(db, &completed, &g.session)
                .await
                .unwrap()
        );
        assert_eq!(g.stub.lists.load(SeqCst), 2);
    })
    .await;
}

// Explore the prefix graph of all 8! orders. Edges use signed receipt
// transactions on two independent clients. Merge prefixes only when their
// remaining events, link states, due order, messages and parent fence agree.
#[tokio::test]
async fn two_replicas_all_orders_of_two_restarts_and_a_question() {
    goal(2, play_orders).await;
}

async fn play_orders(g: &Goal) {
    let db = &g.state.db;
    let mut other = g.state.clone();
    other.db = mongodb::Client::with_uri_str(crate::test_utils::selected_test_database_uri())
        .await
        .unwrap()
        .database(db.name());
    assert!(g.resume(true).await);
    let runs = db.collection::<Document>(COLLECTION_NAME);
    let links = db.collection::<Document>(guild_link::COLLECTION_NAME);
    let run_id = doc! {"_id":&g.run.id};
    let a = doc! {"_id":g.link(2).await.id};
    let b = doc! {"_id":g.link(3).await.id};
    let read = async || {
        (
            runs.find_one(run_id.clone()).await.unwrap().unwrap(),
            links.find_one(a.clone()).await.unwrap().unwrap(),
            links.find_one(b.clone()).await.unwrap().unwrap(),
        )
    };
    let mut initial = read().await;
    // Each branch starts with a live keeper lease, even on a slow host.
    initial.0.insert(
        "lease_until",
        DateTime::from_chrono(Utc::now() + chrono::TimeDelta::minutes(2)),
    );
    g.pause().await;
    let question = jobs(db).find_one(run_id.clone()).await.unwrap().unwrap();
    assert_eq!(question.phase, "waiting");
    let mut states = vec![std::collections::HashMap::new(); 256];
    states[0].insert(String::new(), (initial, 1usize));
    let mut seq = 100;
    for mask in 0..255usize {
        for ((run, left, right), ways) in std::mem::take(&mut states[mask]).into_values() {
            for event in 0..8 {
                let next = mask | (1 << event);
                if next == mask {
                    continue;
                }
                tokio::try_join!(
                    runs.replace_one(run_id.clone(), &run).into_future(),
                    links.replace_one(a.clone(), &left).into_future(),
                    links.replace_one(b.clone(), &right).into_future()
                )
                .unwrap();
                let replica = if mask.count_ones() % 2 == 0 {
                    &g.state
                } else {
                    &other
                };
                seq += 1;
                match event {
                    0..=4 => {
                        let status = ["failed", "queued", "failed", "queued", "completed"][event];
                        push(
                            replica,
                            seq,
                            "work_item.moved",
                            g.snapshot(2, event as i64 + 3, status),
                        )
                        .await;
                    }
                    5 => {
                        push(
                            replica,
                            seq,
                            "work_item.moved",
                            g.snapshot(3, 3, "completed"),
                        )
                        .await
                    }
                    6 => {
                        g.stub.addressed.store(true, SeqCst);
                        let part: Link = bson::from_document(left.clone()).unwrap();
                        push(
                            replica,
                            seq,
                            "guidance.sent",
                            json!({"id":id("gdn"),"work_item_id":part.item,
                                "to":id("agt"),"state":"pending","creator_ref":part.creator_ref}),
                        )
                        .await;
                    }
                    _ => {
                        let pausing=jobs(&replica.db).find_one_and_update(run_id.clone(),
                                doc!{"$set":{"phase":"finishing","reason":authorization::WAIT,"question_id":&question.question_id}})
                                .return_document(mongodb::options::ReturnDocument::After).await.unwrap().unwrap();
                        authorization::parked(&replica.db, &pausing).await.unwrap();
                    }
                }
                let mut snapshot = read().await;
                // Use an ordinal for a fresh due date so adjacent pushes in
                // one millisecond cannot tie. Untouched dates keep their rank.
                for link in [&mut snapshot.1, &mut snapshot.2] {
                    if let Ok(at) = link.get_datetime("due_at")
                        && at.timestamp_millis() > 8
                    {
                        link.insert(
                            "due_at",
                            DateTime::from_millis(i64::from(next.count_ones())),
                        );
                    }
                }
                let run: Run = bson::from_document(snapshot.0.clone()).unwrap();
                assert!(run.has_children && run.sealed.is_none() && !run.revoked);
                assert_eq!(
                    run.reason.as_deref(),
                    (next & 128 != 0).then_some(authorization::WAIT)
                );
                assert!(!requester::actionable(db, &run, false).await.unwrap());
                let mut key = format!("{}-{}-", run.phase, run.communication_revision);
                if let (Ok(left), Ok(right)) = (
                    snapshot.1.get_datetime("due_at"),
                    snapshot.2.get_datetime("due_at"),
                ) {
                    assert_ne!(left, right);
                    key.push(if left < right { 'A' } else { 'B' });
                }
                for (doc, expected) in [
                    (
                        &snapshot.1,
                        (0..5)
                            .rev()
                            .find(|i| next & (1 << i) != 0)
                            .map_or(0, |i| i + 3),
                    ),
                    (&snapshot.2, if next & 32 == 0 { 0 } else { 3 }),
                ] {
                    let part: Link = bson::from_document(doc.clone()).unwrap();
                    assert_eq!(part.revision, expected);
                    assert!(!part.terminal && part.presented_revision.is_none());
                    if !part.pending.is_empty() {
                        assert!(doc.get_datetime("due_at").is_ok());
                    }
                    if expected % 2 == 1 {
                        assert_eq!(part.pending[0].kind, "terminal");
                        assert_eq!(part.pending[0].revision, Some(expected));
                    }
                    for d in &part.pending {
                        key.push_str(&d.kind);
                    }
                    key.push('/');
                }
                assert!(
                    snapshot.0.get_datetime("due_at").is_ok()
                        || snapshot.0.get_datetime("synthesis_due_at").is_ok()
                );
                assert!(run.reason.is_some() || run.phase == "running");
                let entry = states[next].entry(key).or_insert((snapshot, 0));
                entry.1 += ways;
            }
        }
    }
    assert_eq!(
        states[255].len(),
        2,
        "both A-first and B-first deliveries are required"
    );
    assert_eq!(
        states[255].values().map(|(_, ways)| ways).sum::<usize>(),
        40320
    );
    assert_eq!(g.stub.finishes.lock().unwrap().len(), 1); // only the question
    g.snapshot(2, 7, "completed");
    g.snapshot(3, 3, "completed");
    let (row, _lease) = g.continue_question().await;
    modes::finish_model(db, &g.thread().await, "Waiting").await;
    // The continuation changes the parent run. Replay each representative
    // under that run and verify the real acquisition and both outcomes.
    for ((_, mut left, mut right), ways) in std::mem::take(&mut states[255]).into_values() {
        let a_first = left.get_datetime("due_at").unwrap() < right.get_datetime("due_at").unwrap();
        assert_eq!(ways, if a_first { 13440 } else { 26880 });
        for link in [&mut left, &mut right] {
            link.get_document_mut("parent")
                .unwrap()
                .insert("run", &row.id);
        }
        links.replace_one(a.clone(), left).await.unwrap();
        links.replace_one(b.clone(), right).await.unwrap();
        let first = requester::acquire(db, &row.runtime_id)
            .await
            .unwrap()
            .unwrap();
        let expected = if a_first { &a } else { &b };
        assert_eq!(first.id, expected.get_str("_id").unwrap());
        Box::pin(requester::drive(&g.state, db, first, &g.driver)).await;
        g.drain().await;
        let (_, left, right) = read().await;
        for (link, revision) in [(left, 7), (right, 3)] {
            let part: Link = bson::from_document(link).unwrap();
            assert!(part.terminal && part.presented_revision.is_none());
            assert_eq!(part.revision, revision);
        }
    }
    let current = store::owned(db, &row).await.unwrap();
    assert!(
        Box::pin(requester::resume(&g.state, db, &current, &g.driver, None))
            .await
            .unwrap()
    );
    assert_eq!((g.presentations(2), g.presentations(3)), (1, 1));
    modes::finish_model(db, &g.thread().await, "Final").await;
    let final_row = store::owned(db, &row).await.unwrap();
    assert!(!final_row.has_children && final_row.reason.is_none());
    Box::pin(remote::settle(&g.state, db, &final_row, None))
        .await
        .unwrap();
    assert_eq!(
        g.stub.finishes.lock().unwrap()[1].1["result"]["summary"],
        "Final"
    );
}

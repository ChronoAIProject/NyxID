use super::*;

#[tokio::test]
async fn failed_read_after_reservation_leaves_the_full_end_for_synthesis() {
    goal(2, async |g| {
        g.fail().await;
        assert!(g.resume(true).await);
        let thread = g.thread().await;
        response(&g.state.db, &thread).await;
        *g.driver.finish_before_dispatch.lock().unwrap() = Some(thread);
        g.moved(2, 12, 4, "queued").await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.driver.finish_before_dispatch.lock().unwrap().is_none());
        assert!(g.driver.guidance.lock().unwrap().is_empty());
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
        assert_eq!(g.presentations(3), 1);
    })
    .await;
}

#[tokio::test]
async fn csv_that_exceeds_the_encoded_steering_limit_reaches_synthesis() {
    goal(2, async |g| {
        g.fail().await;
        assert!(g.resume(true).await);
        response(&g.state.db, &g.thread().await).await;
        let csv = vec![r#""Y","N""#; 2100].join("\n");
        assert_eq!(csv.len(), 16799);
        let encoded = json!(csv).to_string();
        assert_eq!(encoded.len(), 27300);
        let mut end = g.snapshot(2, 5, "completed");
        let work = &mut end["work_item"];
        work["result"]["summary"] = json!(csv);
        g.stub.ask_data.lock().unwrap().insert(
            format!(
                "/v1/workspaces/{}/work-items/{}",
                g.run.workspace_id,
                work["id"].as_str().unwrap()
            ),
            work.clone(),
        );
        push(&g.state, 13, "work_item.moved", end).await;
        g.drain().await;
        g.finish().await;
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert!(g.driver.reports.lock().unwrap()[2].contains(&encoded));
        assert!(g.driver.guidance.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn restart_between_correction_and_admission_waits_again() {
    goal(1, async |g| {
        let db = &g.state.db;
        g.fail().await;
        assert!(g.resume(false).await);
        let draft = g.finish().await;
        values::correct(&g.state, db, &draft, values::Problem::TooLong(20_001))
            .await
            .unwrap();
        let row = acquire(&g.state).await;
        assert!(values::pending(&row));
        *g.driver.restart_before_correction.lock().unwrap() = Some(g.snapshot(2, 4, "queued"));
        let mut wake = g.state.guild.as_ref().unwrap().wake.subscribe();
        let wait = Box::pin(drive(&g.state, db, row.clone(), &g.driver, &mut wake))
            .await
            .unwrap();
        assert!(g.driver.restart_before_correction.lock().unwrap().is_none());
        assert!(
            wait.is_some(),
            "the refused correction did not return to the child wait"
        );
        let current = store::owned(db, &row).await.unwrap();
        assert!(current.has_children && current.reason.is_none());
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(
            Box::pin(requester::resume(&g.state, db, &current, &g.driver, None))
                .await
                .unwrap()
        );
        assert_eq!(g.presentations(2), 1);
    })
    .await;
}

#[tokio::test]
async fn old_organization_delivery_cannot_close_the_rejoined_part() {
    with_owner(1, true, async |g| {
        let db = &g.state.db;
        let take = async || {
            requester::acquire(db, &g.run.runtime_id)
                .await
                .unwrap()
                .unwrap()
        };
        g.moved(2, 11, 3, "failed").await;
        Box::pin(requester::drive(&g.state, db, take().await, &g.driver)).await;
        let stale = take().await;
        assert!(stale.terminal && stale.pending.is_empty());
        assert!(g.resume(false).await);
        g.moved(2, 12, 4, "queued").await;
        let before = g.link(2).await;
        assert!(before.credential_id != stale.credential_id);
        Box::pin(requester::drive(&g.state, db, stale, &g.driver)).await;
        let after = g.link(2).await;
        assert_eq!(after.phase, "linked");
        assert_eq!(before.pending[0].receipt, after.pending[0].receipt);
        g.finish().await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
    })
    .await;
}

#[tokio::test]
async fn first_organization_delivery_wait_anchors_both_clocks() {
    with_owner(0, true, async |g| {
        let db = &g.state.db;
        store::wait_to_deliver(db, &g.run).await.unwrap();
        let waiting = jobs(db)
            .find_one(doc! {"_id":&g.run.id})
            .await
            .unwrap()
            .unwrap();
        let first = waiting.delivery_wait_at.unwrap().to_chrono();
        assert_eq!(
            waiting.delivery_deadline,
            Some(DateTime::from_chrono(first + limits::CHILD_WAIT))
        );
    })
    .await;
}

#[tokio::test]
async fn verified_progress_at_hour_25_refreshes_only_the_idle_clock() {
    with_owner(1, true, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let draft = g.finish().await;
        let first = Utc::now() - chrono::TimeDelta::hours(25);
        let bound = DateTime::from_chrono(first + limits::CHILD_WAIT);
        let wait = doc! {"finish_attempt":1,"delivery_wait_at":DateTime::from_chrono(first),
        "delivery_deadline":bound};
        change(&g.state.db, &draft, wait).await.unwrap();
        g.moved(2, 12, 4, "queued").await;
        g.moved(2, 13, 5, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        let row = g.finish().await;
        assert_eq!(expired(&row), None);
        assert_eq!(row.delivery_deadline, Some(bound));
        let progress = row.delivery_wait_at.unwrap().to_chrono();
        assert!(Utc::now() - progress < chrono::TimeDelta::minutes(1));
    })
    .await;
}

#[tokio::test]
async fn hour_121_stops_even_a_running_synthesis_and_child_wait() {
    with_owner(1, true, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let db = &g.state.db;
        let first = Utc::now() - chrono::TimeDelta::hours(121);
        let running = store::owned(db, &g.run).await.unwrap();
        let row = change(
            db,
            &running,
            doc! {"delivery_deadline":DateTime::from_chrono(first+limits::CHILD_WAIT)},
        )
        .await
        .unwrap();
        assert_eq!(expired(&row), Some("delivery_timeout"));
        assert!(
            jobs(db)
                .find_one(store::live(&row.id, row.epoch, row.generation))
                .await
                .unwrap()
                .is_none()
        );
        let mut waiting = row.clone();
        waiting.phase = "settled".into();
        waiting.has_children = true;
        assert_eq!(expired(&waiting), Some("delivery_timeout"));
        let mut wake = g.state.guild.as_ref().unwrap().wake.subscribe();
        Box::pin(drive(&g.state, db, row, &g.driver, &mut wake))
            .await
            .unwrap();
        let ended = jobs(db)
            .find_one(doc! {"_id":&g.run.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended.phase, "ended");
        assert_eq!(ended.reason.as_deref(), Some("delivery_timeout"));
    })
    .await;
}

#[tokio::test]
async fn earlier_failure_with_a_new_live_end_is_in_the_sibling_batch() {
    goal(2, async |g| {
        g.fail().await;
        assert!(g.resume(true).await);
        g.finish().await;
        assert_eq!(g.link(2).await.presented_revision, Some(3));
        g.snapshot(2, 5, "completed");
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!((g.presentations(2), g.presentations(3)), (1, 1));
        assert_eq!(g.link(2).await.presented_revision, Some(5));
    })
    .await;
}

#[tokio::test]
async fn legacy_submission_wait_rescans_once_before_trusting_saved_ids() {
    goal(1, async |g| {
        g.fail().await;
        assert!(g.resume(false).await);
        let draft = g.finish().await;
        let db = &g.state.db;
        db.collection::<Link>(guild_link::COLLECTION_NAME)
            .update_one(
                doc! {"_id":g.link(2).await.id},
                doc! {"$unset":{"presented_revision":1}},
            )
            .await
            .unwrap();
        let a = g.snapshot(2, 5, "completed");
        let mut b = a["work_item"].clone();
        b["id"] = json!(format!("wrk_{:026}", 3));
        let row = change(
            db,
            &draft,
            doc! {"finish_attempt":1,"open_children":[b["id"].as_str().unwrap()]},
        )
        .await
        .unwrap();
        g.stub.ask_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/work-items/parts", row.workspace_id),
            json!({"items":[a["work_item"],b]}),
        );
        push(
            &g.state,
            14,
            "work_item.moved",
            json!({"work_item":b,"from":"working","cause":"submit"}),
        )
        .await;
        let lists = g.stub.lists.load(SeqCst);
        assert!(
            !remote::children_closed(db, &row, &g.session).await.unwrap(),
            "the old draft could be submitted"
        );
        assert!(store::owned(db, &row).await.unwrap().has_children);
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(2), 1);
        let final_row = g.finish().await;
        assert!(
            remote::children_closed(db, &final_row, &g.session)
                .await
                .unwrap()
        );
        assert_eq!(g.stub.lists.load(SeqCst) - lists, 2);
    })
    .await;
}

async fn legacy_queue(g: &Goal, idle: bool) {
    let db = &g.state.db;
    assert!(g.resume(true).await);
    let thread = g.thread().await;
    response(db, &thread).await;
    g.moved(2, 11, 2, "working").await;
    let links = db.collection::<Link>(guild_link::COLLECTION_NAME);
    let id = doc! {"_id":g.link(2).await.id};
    let turn = &thread.active_turn.as_ref().unwrap().turn_id;
    links
        .update_one(
            id.clone(),
            doc! {"$set":{"pending.0.turn":turn,"pending.0.steering":true}},
        )
        .await
        .unwrap();
    g.message(12).await;
    overlapping(db).await;
    let state = g.state.clone();
    let event = g.snapshot(2, 3, "completed");
    tokio::spawn(async move { push(&state, 13, "work_item.moved", event).await })
        .await
        .unwrap();
    readiness::stop_test_replica(db).await;
    let before = g.link(2).await;
    assert_eq!(
        before
            .pending
            .iter()
            .map(|d| d.kind.as_str())
            .collect::<Vec<_>>(),
        ["update", "message", "terminal"]
    );
    g.finish().await;
    if idle {
        links
            .update_one(id, doc! {"$pop":{"pending":-1},"$set":{"due_at":null}})
            .await
            .unwrap();
        let parent = store::owned(db, &g.run).await.unwrap();
        assert!(!requester::actionable(db, &parent, false).await.unwrap());
    }
    g.drain().await;
    assert!(g.link(2).await.terminal, "old queue hid the end");
    assert!(g.resume(false).await);
    assert_eq!(g.presentations(2), 1);
    assert!(g.driver.reports.lock().unwrap()[2].contains("Additional data"));
}

#[tokio::test]
async fn upgrade_orders_the_queue_behind_a_reserved_head() {
    goal(1, async |g| legacy_queue(g, false).await).await;
}

#[tokio::test]
async fn upgrade_wakes_an_idle_queue_with_a_deferred_message() {
    goal(1, async |g| legacy_queue(g, true).await).await;
}

#[tokio::test]
async fn deliveries_between_moves_and_a_question_preserve_both_ends() {
    for early_b in [true, false] {
        goal(2, async |g| {
            assert!(g.resume(true).await);
            response(&g.state.db, &g.thread().await).await;
            if early_b {
                g.moved(3, 10, 3, "completed").await;
            }
            g.moved(2, 11, 3, "failed").await;
            g.drain().await;
            assert!(g.link(2).await.terminal);
            g.moved(2, 12, 4, "queued").await;
            g.message(13).await;
            g.moved(2, 14, 5, "failed").await;
            g.drain().await;
            g.pause().await;
            g.moved(2, 15, 6, "queued").await;
            g.moved(2, 16, 7, "completed").await;
            if !early_b {
                g.moved(3, 17, 3, "completed").await;
            }
            let (row, _lease) = g.continue_question().await;
            let db = &g.state.db;
            modes::finish_model(db, &g.thread().await, "Waiting").await;
            g.drain().await;
            let current = store::owned(db, &row).await.unwrap();
            assert!(
                Box::pin(requester::resume(&g.state, db, &current, &g.driver, None))
                    .await
                    .unwrap()
            );
            assert_eq!((g.presentations(2), g.presentations(3)), (1, 1));
        })
        .await;
    }
}

#[tokio::test]
async fn open_parts_refusal_keeps_the_earlier_delivery_wait() {
    with_owner(0, true, async |g| {
        let db = &g.state.db;
        let first = DateTime::from_chrono(Utc::now() - chrono::TimeDelta::hours(2));
        let row = change(db, &g.run, doc! {"delivery_wait_at":first})
            .await
            .unwrap();
        g.stub.open_children.store(true, SeqCst);
        Box::pin(remote::settle(&g.state, db, &row, None))
            .await
            .unwrap();
        let next = acquire(&g.state).await;
        assert_eq!(
            next.delivery_deadline,
            Some(DateTime::from_chrono(
                first.to_chrono() + limits::CHILD_WAIT
            ))
        );
    })
    .await;
}

#[tokio::test]
async fn ambiguous_legacy_presentation_can_repeat_without_losing_the_end() {
    goal(2, async |g| {
        g.fail().await;
        g.snapshot(2, 5, "completed");
        assert!(g.resume(true).await);
        assert_eq!(g.presentations(2), 1);
        g.finish().await;
        // The old admission retained its original failed revision, even
        // when its synthesis input contained the later completion.
        g.state
            .db
            .collection::<Link>(guild_link::COLLECTION_NAME)
            .update_one(
                doc! {"_id":g.link(2).await.id},
                doc! {"$set":{"revision":3_i64},"$unset":{"presented_revision":1}},
            )
            .await
            .unwrap();
        g.moved(3, 14, 3, "completed").await;
        g.drain().await;
        assert!(g.resume(false).await);
        assert_eq!(g.presentations(3), 1);
        assert_eq!(g.link(2).await.presented_revision, Some(5));
        assert!((1..=2).contains(&g.presentations(2)));
    })
    .await;
}

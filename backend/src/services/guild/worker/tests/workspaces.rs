use super::*;
use crate::test_utils::test_auth_user;

pub(super) async fn second(state: &AppState, owner: &str, id: &str) -> String {
    let ws = format!("wsp_{:026}", 2);
    let choice = serde_json::from_value(json!({"workspace_id":ws,"generation":0})).unwrap();
    registration::update(state, &test_auth_user(owner), id, Some(choice))
        .await
        .unwrap();
    assert!(guild::publish_one(state).await.unwrap());
    ws
}

#[tokio::test]
async fn same_agent_and_remote_ids_route_answers_and_authority_to_the_offering_workspace() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let agent = stub.agent.lock().unwrap().clone();
                let a = id("wsp");
                let b = second(&state, &owner, &agent).await;
                slots::limit(db, &owner, 1).await;
                let driver = Driver::default();
                let (held, session) = ready(&state).await;
                let mut work = work();
                work["workspace_id"] = json!(b);
                push(
                    &state,
                    2,
                    "work_item.offered",
                    json!({"work_item":work,"offer":1,"candidates":[party()]}),
                )
                .await;
                let waiting = acquire(&state).await;
                assert_eq!(waiting.workspace_id, b);
                assert!(store::reserve(db, &waiting).await.unwrap().is_none());
                for (i, workspace) in [&a, &b].into_iter().enumerate() {
                    let (row, thread) = if i == 0 {
                        start(&state, &driver, &held, &session).await
                    } else {
                        let row = store::reserve(db, &acquire(&state).await)
                            .await
                            .unwrap()
                            .unwrap();
                        let directory = Directory::connect(&state).await.ok().unwrap();
                        let claim = remote::claim(&state, db, &row, &directory)
                            .await
                            .unwrap()
                            .unwrap();
                        let live = remote::Session::resume(&state, db, &claim)
                            .await
                            .unwrap()
                            .unwrap();
                        start(&state, &driver, &claim, &live).await
                    };
                    assert_eq!(row.workspace_id, *workspace);
                    assert_eq!(
                        execution_share(db, &thread, None)
                            .await
                            .unwrap()
                            .workspace_id,
                        *workspace
                    );
                    if i == 0 {
                        let wrong: WorkspaceId = b.clone().try_into().unwrap();
                        assert!(execution_share(db, &thread, Some(&wrong)).await.is_err());
                        let child = requester::create::Request {
                            department: None,
                            predecessor: None,
                            reviewer: None,
                            max_revisions: None,
                            expected_values: vec![],
                            workspace: Some(b.clone().try_into().unwrap()),
                            operation: Uuid::new_v4(),
                            target: format!("agt_{:026}", 2).try_into().unwrap(),
                            title: "Compare".into(),
                            goal: "Compare".into(),
                            criteria: vec![],
                            coordination: false,
                        };
                        assert!(
                            Box::pin(requester::create::reserve(&state, &thread, child))
                                .await
                                .is_err()
                        );
                        assert!(stub.created.lock().unwrap().is_empty());
                    } else {
                        registration::withdraw(
                            &state,
                            &test_auth_user(&owner),
                            &agent,
                            a.clone().try_into().unwrap(),
                            1,
                        )
                        .await
                        .unwrap();
                        assert!(store::share(db, &held).await.unwrap().is_none());
                        check_turn(db, &thread).await.unwrap();
                        assert!(guild::publish_one(&state).await.unwrap());
                        assert!(store::share(db, &row).await.unwrap().is_some());
                    }
                    response(db, &thread).await;
                    let text = format!("Reply {i}");
                    let result = engine::TurnResult {
                        text: text.clone(),
                        session_id: None,
                        response_id: None,
                        error: None,
                    };
                    Box::pin(engine::finish_turn(
                        db,
                        &thread,
                        &thread.credential_api_key_id,
                        &Uuid::new_v4().to_string(),
                        &result,
                    ))
                    .await
                    .unwrap();
                    let settled = store::owned(db, &row).await.unwrap();
                    remote::settle(&state, db, &settled, None).await.unwrap();
                    assert_eq!(
                        stub.finishes.lock().unwrap()[i].1["result"]["summary"],
                        text
                    );
                    assert!(stub.finish_paths.lock().unwrap()[i].contains(workspace));
                }
                assert_eq!(driver.starts.load(SeqCst), 2);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn narrowing_assignment_stops_the_live_turn_and_closes_outstanding_cards() {
    registration::TEST_READY.scope((),Box::pin(async {
        let (state,owner,remote,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let auth=test_auth_user(&owner);
        let agent=remote.agent.lock().unwrap().clone();
        let choice=|generation,access:&str|serde_json::from_value(json!({"workspace_id":id("wsp"),"generation":generation,"access":access})).unwrap();
        registration::update(&state,&auth,&agent,Some(choice(1,"workspace"))).await.unwrap();
        assert!(guild::publish_one(&state).await.unwrap());
        remote.shared.store(true,SeqCst);
        let coworker=format!("mem_{:026}",2);
        *remote.creator.lock().unwrap()=Some(json!({"type":"member","id":coworker}));
        let (held,session)=ready(&state).await;
        let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
        check_turn(db,&thread).await.unwrap();
        db.collection::<Document>(COLLECTION_NAME).insert_one(doc!{"_id":"waiting","user_id":&owner,
                "runtime_id":&row.runtime_id,"creator_hash":guild::routing::digest(&coworker),
                "agent_id":&agent,"workspace_id":&row.workspace_id,"item":"waiting","offer":2,"remote_id":&row.remote_id,
                "phase":"waiting","reason":authorization::WAIT,"generation":row.generation}).await.unwrap();
        assert!(registration::update(&state,&auth,&agent,Some(choice(1,"owner"))).await.is_err());
        check_turn(db,&thread).await.unwrap();
        registration::update(&state,&auth,&agent,Some(choice(2,"owner"))).await.unwrap();
        assert!(check_turn(db,&thread).await.is_err());
        assert_eq!(jobs(db).count_documents(doc!{"_id":"waiting","revoked":true}).await.unwrap(),1);
        assert!(guild::publish_one(&state).await.unwrap());
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn withdrawing_a_live_share_stops_only_its_execution_and_waiting_cards() {
    let work = async {
        let (state, owner, _, server) = guild::sync::tests::fixture().await;
        let db = &state.db;
        let (held, session) = ready(&state).await;
        let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
        let b = second(&state, &owner, &row.agent_id).await;
        for ws in [&row.workspace_id, &b] {
            db.collection::<Document>(COLLECTION_NAME).insert_one(doc!{"_id":ws,"user_id":&owner,
                "agent_id":&row.agent_id,"workspace_id":ws,"item":"waiting","offer":2,"remote_id":&row.remote_id,
                "phase":"waiting","reason":authorization::WAIT,"generation":1_i64}).await.unwrap();
        }
        check_turn(db, &thread).await.unwrap();
        registration::withdraw(
            &state,
            &test_auth_user(&owner),
            &row.agent_id,
            row.workspace_id.clone().try_into().unwrap(),
            1,
        )
        .await
        .unwrap();
        assert!(check_turn(db, &thread).await.is_err());
        assert_eq!(
            jobs(db)
                .count_documents(doc! {"_id":&row.workspace_id,"revoked":true})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            jobs(db)
                .count_documents(doc! {"_id":&b,"revoked":true})
                .await
                .unwrap(),
            0
        );
        assert!(
            registration::current(db, &owner, &row.agent_id, &b)
                .await
                .unwrap()
                .unwrap()
                .desired
        );
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(work)).await;
}

#[tokio::test]
async fn reservations_rotate_waiting_workspaces_and_keep_owner_budgets() {
    let work = async {
        let (state, owner, stub, server) = guild::sync::tests::fixture().await;
        let db = &state.db;
        let agent = stub.agent.lock().unwrap().clone();
        let a = id("wsp");
        let b = second(&state, &owner, &agent).await;
        let runtime = &state.guild.as_ref().unwrap().runtime_id;
        let queue = db.collection::<Document>(COLLECTION_NAME);
        for (seq, ws) in [&a, &a, &a, &b, &b].into_iter().enumerate() {
            let n = seq as i64;
            queue.insert_one(doc!{"_id":n.to_string(),"user_id":&owner,"runtime_id":runtime,
                "workspace_id":ws,"item":n.to_string(),"event_id":n.to_string(),"root":n.to_string(),
                "agent_id":&agent,"remote_id":id("agt"),"sequence":n,"generation":1_i64,
                "epoch":0_i64,"offer":1_i64,"active":false,"phase":"offered",
                "created_at":DateTime::from_millis(n),"due_at":DateTime::from_millis(n)}).await.unwrap();
        }
        let queue = &queue;
        let take = |n: &'static str| async move {
            queue
                .update_one(
                    doc! {"_id":n},
                    doc! {"$set":{"due_at":DateTime::from_millis(-1)}},
                )
                .await
                .unwrap();
            let row = store::acquire(db, runtime).await.unwrap().unwrap();
            assert_eq!(row.id, n);
            store::reserve(db, &row).await.unwrap()
        };
        assert!(take("2").await.is_none());
        for (idx, n) in ["0", "3", "1", "4"].into_iter().enumerate() {
            if idx == 1 {
                assert!(take("1").await.is_none());
            }
            let row = take(n).await.unwrap();
            store::end(db, &row, "finished").await.unwrap();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        for i in 0..limits::allowance(crate::models::guild_share::OwnerKind::Person).work_hour {
            if i == crate::models::assistant_settings::DEFAULT_MAX_CONCURRENT_SUBAGENT_TURNS as u32
            {
                assert!(take("2").await.is_none());
                queue
                    .update_many(doc! {"active":true}, doc! {"$set":{"active":false}})
                    .await
                    .unwrap();
            }
            let n = i.to_string();
            queue.insert_one(doc!{"_id":format!("prior-{n}"),"user_id":&owner,"workspace_id":&b,
                "item":format!("prior-{n}"),"agent_id":format!("agent-{n}"),"offer":1,"remote_id":id("agt"),
                "admitted_at":DateTime::now(),"active":i<crate::models::assistant_settings::DEFAULT_MAX_CONCURRENT_SUBAGENT_TURNS as u32}).await.unwrap();
        }
        assert!(take("2").await.is_none());
        queue.delete_one(doc! {"_id":"prior-0"}).await.unwrap();
        assert!(take("2").await.is_some());
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(work)).await;
}

pub(super) async fn offered(workspaces: &[&str]) -> Database {
    let db = crate::test_utils::connect_transaction_test_database("workspace_queue").await;
    store::ensure_indexes(&db).await.unwrap();
    let queue = db.collection::<Document>(COLLECTION_NAME);
    for (n, &ws) in workspaces.iter().enumerate() {
        let n = n as i64;
        queue.insert_one(doc!{"_id":n.to_string(),"user_id":"owner","runtime_id":"runtime",
            "workspace_id":ws,"item":n.to_string(),"event_id":n.to_string(),"root":n.to_string(),
            "agent_id":format!("agent-{n}"),"remote_id":format!("remote-{n}"),"sequence":n,"generation":1_i64,
            "epoch":0_i64,"offer":1_i64,"active":false,"phase":"offered",
            "created_at":DateTime::from_millis(n),"due_at":DateTime::from_millis(n)}).await.unwrap();
    }
    db
}

pub(super) async fn next_offer(db: &Database) -> Run {
    store::acquire(db, "runtime").await.unwrap().unwrap()
}

#[tokio::test]
async fn three_agents_in_one_workspace_reserve_concurrently_without_waiting() {
    let db = offered(&["a", "a", "a"]).await;
    let a = next_offer(&db).await;
    let b = next_offer(&db).await;
    let c = next_offer(&db).await;
    let (third, second, first) = tokio::join!(
        store::reserve(&db, &c),
        store::reserve(&db, &b),
        store::reserve(&db, &a),
    );
    for result in [first, second, third] {
        assert_eq!(result.unwrap().unwrap().phase, "claiming");
    }
    assert_eq!(
        jobs(&db)
            .count_documents(doc! {"active":true})
            .await
            .unwrap(),
        3
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn free_capacity_skips_the_line_and_wakes_the_older_workspace_in_backoff() {
    let db = offered(&["a", "b"]).await;
    jobs(&db)
        .update_one(
            doc! {"_id":"0"},
            vec![doc! {"$set":{
                "capacity_wait":true,"due_at":{"$add":["$$NOW",60_000]}
            }}],
        )
        .await
        .unwrap();
    let newer = next_offer(&db).await;
    assert_eq!(newer.workspace_id, "b");
    assert!(store::reserve(&db, &newer).await.unwrap().is_some());
    let older = next_offer(&db).await;
    assert_eq!(older.workspace_id, "a");
    assert!(store::reserve(&db, &older).await.unwrap().is_some());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn each_release_wakes_one_waiter_by_workspace_wait_time() {
    let db = offered(&["a", "a", "a", "a", "b"]).await;
    let pending = doc! {"_id":{"$in":["3","4"]}};
    jobs(&db)
        .update_many(
            pending.clone(),
            doc! {"$set":{"phase":"deferred"},"$unset":{"due_at":""}},
        )
        .await
        .unwrap();
    let mut running = vec![];
    for _ in 0..3 {
        let row = next_offer(&db).await;
        running.push(store::reserve(&db, &row).await.unwrap().unwrap());
    }
    jobs(&db)
        .update_many(
            pending,
            doc! {"$set":{"phase":"offered"},"$currentDate":{"due_at":true}},
        )
        .await
        .unwrap();
    // Both wait. The older offer belongs to the workspace just served.
    for _ in 0..2 {
        let row = next_offer(&db).await;
        assert!(store::reserve(&db, &row).await.unwrap().is_none());
    }
    assert!(store::acquire(&db, "runtime").await.unwrap().is_none());
    for (slot, expected) in running.iter().zip(["b", "a"]) {
        store::end(&db, slot, "finished").await.unwrap();
        let row = next_offer(&db).await;
        assert_eq!(row.workspace_id, expected);
        assert!(store::acquire(&db, "runtime").await.unwrap().is_none());
        assert!(store::reserve(&db, &row).await.unwrap().is_some());
        assert_eq!(
            jobs(&db)
                .count_documents(doc! {"active":true})
                .await
                .unwrap(),
            3
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn an_exhausted_root_and_busy_agents_or_items_cannot_hold_another_offer() {
    let db = offered(&["a", "a", "a", "b"]).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    for n in 0..limits::STARTS_PER_ROOT {
        queue
            .insert_one(
                doc! {"_id":format!("past-{n}"),"user_id":"owner","workspace_id":"a","root":"0",
                "item":format!("past-{n}"),"admitted_at":DateTime::now(),"active":false},
            )
            .await
            .unwrap();
    }
    queue.insert_one(doc!{"_id":"busy","user_id":"owner","agent_id":"agent-1","workspace_id":"a","item":"2","active":true}).await.unwrap();
    let a = next_offer(&db).await;
    let b = next_offer(&db).await;
    let c = next_offer(&db).await;
    let d = next_offer(&db).await;
    assert_eq!(d.workspace_id, "b");
    assert!(store::reserve(&db, &d).await.unwrap().is_some());
    for blocked in [a, b, c] {
        assert!(store::reserve(&db, &blocked).await.unwrap().is_none());
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_single_hourly_start_goes_to_the_waiting_workspace_before_a_new_offer() {
    let db = offered(&["a", "b"]).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    for n in 1..limits::allowance(crate::models::guild_share::OwnerKind::Person).work_hour {
        queue
            .insert_one(
                doc! {"_id":format!("past-{n}"),"user_id":"owner","workspace_id":"b",
                "item":format!("past-{n}"),"admitted_at":DateTime::now(),"active":false},
            )
            .await
            .unwrap();
    }
    queue
        .update_one(
            doc! {"_id":"0"},
            vec![doc! {"$set":{"capacity_wait":true,
            "due_at":{"$add":["$$NOW",60_000]}}}],
        )
        .await
        .unwrap();
    let new = next_offer(&db).await;
    assert_eq!(new.workspace_id, "b");
    assert!(store::reserve(&db, &new).await.unwrap().is_none());
    let older = next_offer(&db).await;
    assert_eq!(older.workspace_id, "a");
    assert!(store::reserve(&db, &older).await.unwrap().is_some());
    assert!(store::acquire(&db, "runtime").await.unwrap().is_none());
    db.drop().await.unwrap();
}

async fn owner_writes(db: &Database) -> i64 {
    db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
        .find_one(doc! {"_id":"owner"})
        .await
        .unwrap()
        .map_or(0, |fence| fence.get_i64("revision").unwrap())
}

#[tokio::test]
async fn a_long_line_is_served_once_and_leaves_the_owners_write_row_alone() {
    let line = ["a", "b"].repeat(20);
    let db = offered(&line).await;
    for n in 0..line.len() {
        jobs(&db)
            .update_one(
                doc! {"_id":n.to_string()},
                doc! {"$set":{"agent_id":format!("agent-{}", n % 10)}},
            )
            .await
            .unwrap();
    }
    let take = async || {
        let row = store::acquire(&db, "runtime").await.unwrap()?;
        if store::keeps_waiting(&db, &row).await.unwrap() {
            return Some(None);
        }
        Some(store::reserve(&db, &row).await.unwrap())
    };
    // Three servers take the whole line at once.
    let first = futures::future::join_all((0..48).map(|_| async {
        let mut running = vec![];
        while let Some(done) = take().await {
            running.extend(done);
        }
        running
    }))
    .await;
    let running = first.into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(running.len(), 3);
    assert!(owner_writes(&db).await <= 12);
    assert_eq!(
        jobs(&db)
            .count_documents(doc! {"local_wait.reason":"busy","capacity_wait":true})
            .await
            .unwrap(),
        37
    );
    // Every release passes its slot on. A lost wake would need the retry,
    // which comes later than this limit.
    let served = std::sync::Mutex::new(vec![]);
    let finish = async |run: Run| {
        served.lock().unwrap().push(run.id.clone());
        store::end(&db, &run, "finished").await.unwrap();
    };
    for run in running {
        finish(run).await;
    }
    let work = futures::future::join_all((0..12).map(|_| async {
        while served.lock().unwrap().len() < line.len() {
            match take().await {
                Some(Some(run)) => finish(run).await,
                Some(None) => {}
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    }));
    tokio::time::timeout(Duration::from_secs(40), work)
        .await
        .unwrap();
    let mut served = served.into_inner().unwrap();
    served.sort();
    served.dedup();
    assert_eq!(served.len(), line.len());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn only_the_first_offer_past_a_full_hour_needs_the_owners_write_row() {
    let db = offered(&["a", "a", "b"]).await;
    history(
        &db,
        limits::allowance(crate::models::guild_share::OwnerKind::Person).work_hour,
        DateTime::now(),
    )
    .await;
    let first = next_offer(&db).await;
    assert!(!store::keeps_waiting(&db, &first).await.unwrap());
    assert!(store::reserve(&db, &first).await.unwrap().is_none());
    for _ in 0..2 {
        let row = next_offer(&db).await;
        assert!(store::keeps_waiting(&db, &row).await.unwrap());
    }
    assert_eq!(owner_writes(&db).await, 1);
    let told = doc! {"user_id":"owner","reason":"hour"};
    let notices =
        db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
    assert_eq!(notices.count_documents(told).await.unwrap(), 1);
    let waiting = doc! {"local_wait.reason":"hour","capacity_wait":true};
    assert_eq!(jobs(&db).count_documents(waiting).await.unwrap(), 3);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn an_item_still_held_by_another_person_passes_the_slot_on() {
    let db = offered(&["a", "b"]).await;
    db.collection::<Document>(COLLECTION_NAME)
        .insert_one(
            doc! {"_id":"held","user_id":"other","agent_id":"theirs","workspace_id":"a",
            "item":"0","active":true},
        )
        .await
        .unwrap();
    db.collection::<Document>(crate::models::assistant_settings::COLLECTION_NAME)
        .insert_one(doc! {"_id":"owner","max_concurrent_subagent_turns":1})
        .await
        .unwrap();
    let held = next_offer(&db).await;
    let next = next_offer(&db).await;
    assert!(store::keeps_waiting(&db, &next).await.unwrap());
    assert!(store::keeps_waiting(&db, &held).await.unwrap());
    let row = next_offer(&db).await;
    assert_eq!(row.id, next.id);
    assert!(!store::keeps_waiting(&db, &row).await.unwrap());
    assert!(store::reserve(&db, &row).await.unwrap().is_some());
    db.drop().await.unwrap();
}

async fn history(db: &Database, n: u32, time: DateTime) {
    let entries = (0..n).map(|i| {
        doc! {"_id":format!("old-{i}"),"workspace_id":"a","user_id":"owner",
        "item":format!("old-{i}"),"root":format!("old-{i}"),"admitted_at":time,"active":false}
    });
    db.collection::<Document>(COLLECTION_NAME)
        .insert_many(entries)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_full_hour_waits_for_the_oldest_admission_and_two_servers_cannot_spend_the_last_slot() {
    let db = offered(&["a", "b", "c"]).await;
    let at = Utc::now() - chrono::TimeDelta::minutes(38);
    let most = limits::allowance(crate::models::guild_share::OwnerKind::Person).work_hour;
    history(&db, most - 1, DateTime::from_chrono(at)).await;
    let one = next_offer(&db).await;
    let two = next_offer(&db).await;
    let (a, b) = tokio::join!(store::reserve(&db, &one), store::reserve(&db, &two));
    let reserved = a.unwrap().unwrap();
    assert!(b.unwrap().is_none());
    let earlier = DateTime::from_chrono(Utc::now() - chrono::TimeDelta::hours(1));
    let queue = db.collection::<Document>(COLLECTION_NAME);
    queue
        .update_one(
            doc! {"_id":&reserved.id},
            doc! {"$set":{"admitted_at":DateTime::now()}},
        )
        .await
        .unwrap();
    store::end(&db, &reserved, "submitted").await.unwrap();
    for _ in 0..2 {
        let row = next_offer(&db).await;
        assert!(store::reserve(&db, &row).await.unwrap().is_none());
        let doc = queue.find_one(doc! {"_id":&row.id}).await.unwrap().unwrap();
        let wait = doc.get_document("local_wait").unwrap();
        assert_eq!(wait.get_str("reason").unwrap(), "hour");
        assert_eq!(
            *wait.get_datetime("until").unwrap(),
            DateTime::from_chrono(at + chrono::TimeDelta::hours(1))
        );
    }
    assert_eq!(
        db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION)
            .count_documents(doc! {"user_id":"owner","pending":true})
            .await
            .unwrap(),
        1
    );
    queue
        .update_one(doc! {"_id":"old-0"}, doc! {"$set":{"admitted_at":earlier}})
        .await
        .unwrap();
    queue
        .update_one(doc! {"_id":"1"}, doc! {"$currentDate":{"due_at":true}})
        .await
        .unwrap();
    let row = next_offer(&db).await;
    assert!(store::reserve(&db, &row).await.unwrap().is_some());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_continuation_needs_an_agent_slot_but_can_pass_full_root_and_daily_windows() {
    for (reason, generation, allowed) in [
        ("authorization", 1_i64, true),
        ("lost", 1, true),
        ("turn_failed", 1, false),
        ("lost", 2, false),
    ] {
        let db = offered(&["a", "b"]).await;
        history(
            &db,
            limits::allowance(crate::models::guild_share::OwnerKind::Person).work_day - 1,
            DateTime::from_chrono(Utc::now() - chrono::TimeDelta::hours(8)),
        )
        .await;
        let queue = db.collection::<Document>(COLLECTION_NAME);
        queue
            .update_many(
                doc! {"_id":{"$in":(0..limits::STARTS_PER_ROOT-1).map(|n|format!("old-{n}")).collect::<Vec<_>>()}},
                doc! {"$set":{"root":"0"}},
            )
            .await
            .unwrap();
        queue.insert_one(doc!{"_id":"prior","user_id":"owner","workspace_id":"a","root":"0","item":"0","runtime_id":"runtime",
            "agent_id":"agent-0","remote_id":"remote-0","generation":generation,"phase":"ended","sequence":-1_i64,"reason":reason,
            "fence":1,"offer":0,"answered":true,"admitted_at":DateTime::now()}).await.unwrap();
        let a = next_offer(&db).await;
        let b = next_offer(&db).await;
        assert!(store::reserve(&db, &b).await.unwrap().is_none());
        assert_eq!(store::reserve(&db, &a).await.unwrap().is_some(), allowed);
        assert_eq!(
            queue
                .count_documents(doc! {"local_wait.reason":"day"})
                .await
                .unwrap(),
            if allowed { 1 } else { 2 }
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn live_assistant_concurrency_sets_the_owner_slots_across_workspaces() {
    let db = offered(&["a", "b", "a", "b"]).await;
    let settings = db.collection::<Document>(crate::models::assistant_settings::COLLECTION_NAME);
    settings
        .insert_one(doc! {"_id":"owner","max_concurrent_subagent_turns":1})
        .await
        .unwrap();
    let first = next_offer(&db).await;
    assert!(store::reserve(&db, &first).await.unwrap().is_some());
    let second = next_offer(&db).await;
    assert!(store::reserve(&db, &second).await.unwrap().is_none());
    assert_eq!(
        jobs(&db)
            .count_documents(doc! {"local_wait.reason":"busy"})
            .await
            .unwrap(),
        1
    );
    settings
        .update_one(
            doc! {"_id":"owner"},
            doc! {"$set":{"max_concurrent_subagent_turns":4}},
        )
        .await
        .unwrap();
    for _ in 0..3 {
        let row = next_offer(&db).await;
        assert!(store::reserve(&db, &row).await.unwrap().is_some());
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn capacity_hints_cross_replicas_on_wait_and_clear() {
    let db = offered(&["a", "a"]).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    let (wake, mut worker) = tokio::sync::broadcast::channel(8);
    let (signal, mut hints) = tokio::sync::broadcast::channel(8);
    let probe = async {
        // Wait for the subscription without depending on a sleep for startup.
        loop {
            queue
                .update_one(
                    doc! {"_id":"1"},
                    doc! {"$set":{"reason":uuid::Uuid::new_v4().to_string()}},
                )
                .await
                .unwrap();
            if tokio::time::timeout(Duration::from_millis(100), worker.recv())
                .await
                .is_ok()
            {
                break;
            }
        }
        queue
            .update_one(
                doc! {"_id":"1"},
                doc! {"$set":{"active":true,"agent_id":"agent-0"}},
            )
            .await
            .unwrap();
        let a = next_offer(&db).await;
        assert!(store::reserve(&db, &a).await.unwrap().is_none());
        assert_eq!(hints.recv().await.unwrap(), "a");
        queue
            .update_one(
                doc! {"_id":"1"},
                doc! {"$set":{"active":false,"due_at":null}},
            )
            .await
            .unwrap();
        queue
            .update_one(doc! {"_id":"0"}, doc! {"$currentDate":{"due_at":true}})
            .await
            .unwrap();
        let a = next_offer(&db).await;
        assert!(store::reserve(&db, &a).await.unwrap().is_some());
        assert_eq!(hints.recv().await.unwrap(), "a");
    };
    tokio::select! {
        _=listen(&db,&wake,&signal)=>panic!("listener stopped"),
        done=tokio::time::timeout(Duration::from_secs(10),probe)=>done.unwrap(),
    }
    db.drop().await.unwrap();
}

async fn full_goal(db: &Database, oldest: DateTime) {
    history(db, limits::STARTS_PER_ROOT, DateTime::now()).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    queue
        .update_many(
            doc! {"user_id":"owner","admitted_at":{"$type":"date"}},
            doc! {"$set":{"root":"0"}},
        )
        .await
        .unwrap();
    queue
        .update_one(doc! {"_id":"old-0"}, doc! {"$set":{"admitted_at":oldest}})
        .await
        .unwrap();
}

#[tokio::test]
async fn a_goal_starts_again_as_soon_as_its_oldest_start_leaves_the_day() {
    let db = offered(&["a"]).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    let day = chrono::TimeDelta::days(1);
    let release = Utc::now() + chrono::TimeDelta::seconds(35);
    full_goal(&db, DateTime::from_chrono(release - day)).await;
    queue
        .insert_one(
            doc! {"_id":"continued","workspace_id":"a","user_id":"owner","item":"continued",
            "root":"0","continuation":true,"admitted_at":DateTime::now()},
        )
        .await
        .unwrap();
    let row = next_offer(&db).await;
    assert!(store::reserve(&db, &row).await.unwrap().is_none());
    let waiting = queue.find_one(doc! {"_id":"0"}).await.unwrap().unwrap();
    let wait = waiting.get_document("local_wait").unwrap();
    assert_eq!(wait.get_str("reason").unwrap(), "root");
    let at = DateTime::from_chrono(release);
    assert_eq!(*wait.get_datetime("until").unwrap(), at);
    assert_eq!(*waiting.get_datetime("due_at").unwrap(), at);
    let notice = db
        .collection::<Document>(crate::services::assistant_service_execution::COLLECTION)
        .find_one(doc! {"user_id":"owner","reason":"root","questions":false})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        notice.get_datetime("expires_at").unwrap().to_chrono()
            - notice.get_datetime("created_at").unwrap().to_chrono(),
        day
    );
    queue
        .update_one(
            doc! {"_id":"old-0"},
            doc! {"$set":{"admitted_at":DateTime::from_chrono(Utc::now()-day)}},
        )
        .await
        .unwrap();
    queue
        .update_one(doc! {"_id":"0"}, doc! {"$currentDate":{"due_at":true}})
        .await
        .unwrap();
    let ready = next_offer(&db).await;
    assert!(store::reserve(&db, &ready).await.unwrap().is_some());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_full_goal_leaves_the_same_owners_other_goal_eligible_for_the_last_slot() {
    let db = offered(&["a", "a"]).await;
    db.collection::<Document>(crate::models::assistant_settings::COLLECTION_NAME)
        .insert_one(doc! {"_id":"owner","max_concurrent_subagent_turns":1})
        .await
        .unwrap();
    full_goal(&db, DateTime::now()).await;
    let first = next_offer(&db).await;
    let other = next_offer(&db).await;
    // The older offer has not yet learned that its goal is full.
    let reserved = store::reserve(&db, &other).await.unwrap().unwrap();
    assert_eq!(reserved.root, "1");
    store::end(&db, &reserved, "finished").await.unwrap();
    assert!(store::reserve(&db, &first).await.unwrap().is_none());
    let queue = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(queue.count_documents(doc!{"local_wait.reason":"root","$expr":{"$lte":["$due_at",{"$add":["$$NOW",60_000]}]}}).await.unwrap(),1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn the_latest_release_wins_between_the_owner_and_goal_windows() {
    let db = offered(&["a"]).await;
    let now = Utc::now();
    let day = chrono::TimeDelta::days(1);
    let hour = chrono::TimeDelta::hours(1);
    let goal_start = now - chrono::TimeDelta::hours(9);
    full_goal(&db, DateTime::from_chrono(goal_start)).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    let hour_start = now - chrono::TimeDelta::minutes(12);
    let others = limits::allowance(crate::models::guild_share::OwnerKind::Person).work_hour
        - limits::STARTS_PER_ROOT;
    queue
        .insert_many((0..=others).map(|n| {
            doc! {"workspace_id":"a","user_id":"owner","item":format!("other-{n}"),
            "root":format!("other-{n}"),"admitted_at":DateTime::from_chrono(hour_start)}
        }))
        .await
        .unwrap();
    for (reason, release) in [("root", goal_start + day), ("hour", hour_start + hour)] {
        let row = next_offer(&db).await;
        assert!(store::reserve(&db, &row).await.unwrap().is_none());
        assert_eq!(queue.count_documents(doc! {"_id":"0","local_wait.reason":reason,"local_wait.until":DateTime::from_chrono(release)}).await.unwrap(),1);
        queue.update_one(doc! {"_id":"old-0"},doc! {"$set":{"admitted_at":DateTime::from_chrono(now-day+chrono::TimeDelta::minutes(10))}}).await.unwrap();
        queue
            .update_one(doc! {"_id":"0"}, doc! {"$currentDate":{"due_at":true}})
            .await
            .unwrap();
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn organization_starts_share_one_budget_and_notices_go_only_to_its_admins() {
    let db = offered(&["a", "b"]).await;
    let queue = db.collection::<Document>(COLLECTION_NAME);
    queue
        .update_many(doc! {}, doc! {"$set":{"owner_kind":"organization"}})
        .await
        .unwrap();
    let at = DateTime::from_chrono(Utc::now() - chrono::TimeDelta::minutes(35));
    let most = limits::allowance(crate::models::guild_share::OwnerKind::Organization).work_hour;
    history(&db, most - 1, at).await;
    let first = next_offer(&db).await;
    let active = store::reserve(&db, &first).await.unwrap().unwrap();
    queue
        .update_one(doc! {"_id":&active.id}, doc! {"$set":{"admitted_at":at}})
        .await
        .unwrap();
    store::end(&db, &active, "submitted").await.unwrap();
    let members = db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME);
    for role in ["admin", "member"] {
        members.insert_one(doc!{"_id":role,"org_user_id":"owner","member_user_id":role,"role":role,"created_at":DateTime::now()}).await.unwrap();
    }
    let other = next_offer(&db).await;
    assert!(store::reserve(&db, &other).await.unwrap().is_none());
    let notices =
        db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
    assert_eq!(
        notices
            .count_documents(doc! {"pending":true})
            .await
            .unwrap(),
        1
    );
    let notice = notices
        .find_one(doc! {"user_id":"admin","organization":"owner","reason":"hour"})
        .await
        .unwrap()
        .unwrap();
    members.delete_one(doc! {"_id":"admin"}).await.unwrap();
    let state = crate::test_utils::test_app_state(db.clone());
    guild::capacity::deliver(&state, &notice, &mut false)
        .await
        .unwrap();
    assert_eq!(
        notices
            .count_documents(doc! {"pending":true})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

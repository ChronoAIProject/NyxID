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
        let (held,session)=ready(&state).await;
        let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
        check_turn(db,&thread).await.unwrap();
        db.collection::<Document>(COLLECTION_NAME).insert_one(doc!{"_id":"waiting","user_id":&owner,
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
        for i in 0..limits::STARTS_PER_HOUR {
            if i == limits::ACTIVE_PER_OWNER {
                assert!(take("2").await.is_none());
                queue
                    .update_many(doc! {"active":true}, doc! {"$set":{"active":false}})
                    .await
                    .unwrap();
            }
            let n = i.to_string();
            queue.insert_one(doc!{"_id":format!("prior-{n}"),"user_id":&owner,"workspace_id":&b,
                "item":format!("prior-{n}"),"agent_id":format!("agent-{n}"),"offer":1,"remote_id":id("agt"),
                "admitted_at":DateTime::now(),"active":i<limits::ACTIVE_PER_OWNER}).await.unwrap();
        }
        assert!(take("2").await.is_none());
        queue.delete_one(doc! {"_id":"prior-0"}).await.unwrap();
        assert!(take("2").await.is_some());
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(work)).await;
}

async fn offered(workspaces: &[&str]) -> Database {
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

async fn next_offer(db: &Database) -> Run {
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
    for n in 1..limits::STARTS_PER_HOUR {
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

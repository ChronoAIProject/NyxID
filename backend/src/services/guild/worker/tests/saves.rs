use super::*;
use crate::test_utils::test_auth_user;

pub(super) async fn save(state: &AppState, row: &Run, access: &str) {
    let choice=serde_json::from_value(json!({"workspace_id":row.workspace_id,"generation":row.generation,"description":"Edited","access":access})).unwrap();
    Box::pin(registration::update(
        state,
        &test_auth_user(&row.user_id),
        &row.agent_id,
        Some(choice),
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn workspace_description_save_keeps_the_live_turn_and_lease() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &driver, &held, &session).await;
                response(db, &thread).await;
                save(&state, &row, "owner").await;
                store::renew(db, &held).await.unwrap();
                let current = store::owned(db, &row).await.unwrap();
                assert_eq!(current.generation, row.generation + 1);
                assert_eq!(current.epoch, row.epoch);
                assert!(store::observed(db, &current).await.unwrap().is_some());
                turn::watch(db, &thread, row.turn_id.as_ref().unwrap())
                    .await
                    .unwrap();
                guild::sync::one(&state, &row.runtime_id).await.unwrap();
                check_turn(db, &thread).await.unwrap();
                refresh::complete(db, &thread).await;
                remote::settle(&state, db, &store::owned(db, &row).await.unwrap(), None)
                    .await
                    .unwrap();
                assert_eq!(
                    stub.finishes.lock().unwrap()[0].1["result"]["summary"],
                    "Finished"
                );
                assert_eq!(driver.starts.load(SeqCst), 1);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_description_save_keeps_every_running_goal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                slots::limit(db, &owner, 3).await;
                let driver = Driver::default();
                let (held, session) = ready(&state).await;
                let (first, one) = start(&state, &driver, &held, &session).await;
                let (held, session) =
                    parents::claim_goal(&state, &stub, &first.workspace_id, 10).await;
                let (second, two) = start(&state, &driver, &held, &session).await;
                assert_ne!(one.id, two.id);
                save(&state, &first, "owner").await;
                // The edited share is active again after its registration.
                guild::sync::one(&state, &first.runtime_id).await.unwrap();
                for (row, thread) in [(&first, &one), (&second, &two)] {
                    let current = store::owned(db, row).await.unwrap();
                    assert_eq!(current.generation, row.generation + 1);
                    assert_eq!(current.epoch, row.epoch);
                    turn::watch(db, thread, row.turn_id.as_ref().unwrap())
                        .await
                        .unwrap();
                    check_turn(db, thread).await.unwrap();
                }
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_description_save_keeps_the_waiting_approval() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                modes::mode(db, &held.agent_id, "ask_every_time").await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let card = modes::ask(&state, &thread).await;
                remote::settle(
                    &state,
                    db,
                    &store::owned(db, &row).await.unwrap(),
                    Some(authorization::WAIT),
                )
                .await
                .unwrap();
                save(&state, &row, "owner").await;
                guild::sync::one(&state, &row.runtime_id).await.unwrap();
                assert!(
                    authorization::review(db, &thread, &card.id)
                        .await
                        .unwrap()
                        .is_some()
                );
                Box::pin(acks::decide(db, &row.user_id, &thread.id, &card.id, true))
                    .await
                    .unwrap();
                let wake = acquire(&state).await;
                assert_eq!(wake.generation, row.generation + 1);
                authorization::resume(&state, db, &wake).await.unwrap();
                assert_eq!(stub.resumes.lock().unwrap().len(), 1);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_narrowing_keeps_owner_and_releases_coworker() {
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        db.collection::<Share>(guild_share::COLLECTION_NAME).update_one(doc!{},doc!{"$set":{"access":"workspace"}}).await.unwrap();
        stub.shared.store(true,SeqCst);
        let (held,_)=ready(&state).await;
        let mut other=held.clone();
        other.id=Uuid::new_v4().to_string();
        other.item=format!("wrk_{:026}",2);
        other.root=other.item.clone();
        other.run_id=Some(format!("run_{:026}",2));
        other.creator_hash=Some(guild::routing::digest(&format!("mem_{:026}",2)));
        let mut other=bson::to_document(&other).unwrap();
        other.insert("originator_hash",guild::routing::digest(&id("mem")));
        other.extend(doc!{"active":false,"due_at":null,"lease_until":null,"phase":"waiting","reason":"authorization","card":"old"});
        jobs(db).clone_with_type::<Document>().insert_one(other).await.unwrap();
        save(&state,&held,"owner").await;
        assert_eq!(store::owned(db,&held).await.unwrap().generation,held.generation+1);
        let revoked=acquire(&state).await;
        assert!(revoked.revoked);
        assert_eq!(revoked.item,format!("wrk_{:026}",2));
        server.abort();
        db.drop().await.unwrap();
    })).await
}

#[tokio::test]
async fn workspace_withdrawal_recovers_a_lost_approval_after_restart() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                modes::mode(db, &held.agent_id, "ask_every_time").await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let card = modes::ask(&state, &thread).await;
                remote::settle(
                    &state,
                    db,
                    &store::owned(db, &row).await.unwrap(),
                    Some(authorization::WAIT),
                )
                .await
                .unwrap();
                registration::withdraw(
                    &state,
                    &test_auth_user(&row.user_id),
                    &row.agent_id,
                    row.workspace_id.clone().try_into().unwrap(),
                    row.generation,
                )
                .await
                .unwrap();
                authorization::resume(&state, db, &acquire(&state).await)
                    .await
                    .unwrap();
                assert!(
                    authorization::review(db, &thread, &card.id)
                        .await
                        .unwrap()
                        .is_none()
                );
                assert_eq!(
                    jobs(db)
                        .count_documents(doc! {"_id":&row.id,"phase":"ended"})
                        .await
                        .unwrap(),
                    1
                );
                for status in [503, 409] {
                    stub.resume_status.store(status, SeqCst);
                    let wake = state.guild.as_ref().unwrap().wake.subscribe();
                    let job = acquire(&state).await;
                    Box::pin(process(&state, db, job, &Driver::default(), wake, None)).await;
                    jobs(db)
                        .update_one(
                            doc! {"_id":&row.id,"resume_due_at":{"$type":"date"}},
                            doc! {"$currentDate":{"resume_due_at":true}},
                        )
                        .await
                        .unwrap();
                }
                assert_eq!(stub.resumes.lock().unwrap()[0]["run_id"], id("run"));
                assert_eq!(stub.resumes.lock().unwrap().len(), 2);
                assert_eq!(
                    stub.resume_keys.lock().unwrap().as_slice(),
                    vec![format!("lost-{}", id("run")); 2]
                );
                assert!(store::acquire(db, &row.runtime_id).await.unwrap().is_none());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_child_reads_ancestors_as_runtime_and_still_rejects_cycles() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                for visible in [true, false] {
                    let (state, _, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let (mut held, session) = ready(&state).await;
                    let root = format!("wrk_{:026}", 3);
                    held.root = root.clone();
                    jobs(db)
                        .update_one(store::local(&held), doc! {"$set":{"root":&root}})
                        .await
                        .unwrap();
                    let (_, thread) = start(&state, &Driver::default(), &held, &session).await;
                    stub.foreign_target.store(true, SeqCst);
                    stub.open_target.store(true, SeqCst);
                    let mut part = work();
                    part["root_id"] = json!(root);
                    part["parent_id"] = json!(root);
                    part["depth"] = json!(1);
                    *stub.returned.lock().unwrap() = Some(part);
                    let mut ancestor = work();
                    ancestor["id"] = json!(root);
                    ancestor["root_id"] = json!(root);
                    ancestor["assignee"] = json!({"type":"agent","id":format!("agt_{:026}",2)});
                    *stub.ancestor.lock().unwrap() = Some(ancestor.clone());
                    let reserve = || {
                        requester::create::reserve(
                            &state,
                            &thread,
                            requester::create::Request {
                                part: None,
                                reviewer: None,
                                max_revisions: None,
                                expected_values: vec![],
                                workspace: None,
                                operation: Uuid::new_v4(),
                                target: format!("agt_{:026}", 2).try_into().unwrap(),
                                title: "Research".into(),
                                goal: "Compare options".into(),
                                criteria: vec![],
                                coordination: false,
                            },
                        )
                    };
                    assert!(Box::pin(reserve()).await.is_err());
                    assert_eq!(stub.ancestor_reads.load(SeqCst), 1);
                    ancestor["assignee"] = json!({"type":"agent","id":format!("agt_{:026}",4)});
                    *stub.ancestor.lock().unwrap() =
                        Some(if visible { ancestor } else { Value::Null });
                    Box::pin(reserve()).await.unwrap();
                    let link = requester::acquire(db, &held.runtime_id)
                        .await
                        .unwrap()
                        .unwrap();
                    Box::pin(requester::drive(&state, db, link, &Driver::default())).await;
                    assert_eq!(stub.created.lock().unwrap()[0].1["parent_id"], id("wrk"));
                    server.abort();
                    db.drop().await.unwrap();
                }
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_child_creation_reaches_departments_below_departments() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                for (depth, allowed) in [
                    (3, true),
                    (limits::MAX_DEPTH - 1, true),
                    (limits::MAX_DEPTH, false),
                ] {
                    let (state, _, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let (mut held, session) = ready(&state).await;
                    let root = format!("wrk_{:026}", 9);
                    held.root = root.clone();
                    jobs(db)
                        .update_one(store::local(&held), doc! {"$set":{"root":&root}})
                        .await
                        .unwrap();
                    let (_, thread) = start(&state, &Driver::default(), &held, &session).await;
                    stub.foreign_target.store(true, SeqCst);
                    stub.open_target.store(true, SeqCst);
                    let mut part = work();
                    part["root_id"] = json!(root);
                    part["parent_id"] = json!(format!("wrk_{:026}", 3));
                    part["depth"] = json!(depth);
                    *stub.returned.lock().unwrap() = Some(part);
                    *stub.ancestor.lock().unwrap() = Some(Value::Null);
                    let made = Box::pin(requester::create::reserve(
                        &state,
                        &thread,
                        requester::create::Request {
                            part: None,
                            reviewer: None,
                            max_revisions: None,
                            expected_values: vec![],
                            workspace: None,
                            operation: Uuid::new_v4(),
                            target: format!("agt_{:026}", 2).try_into().unwrap(),
                            title: "Research".into(),
                            goal: "Compare options".into(),
                            criteria: vec![],
                            coordination: false,
                        },
                    ))
                    .await;
                    assert_eq!(made.is_ok(), allowed, "depth {depth}: {made:?}");
                    server.abort();
                    db.drop().await.unwrap();
                }
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_access_loss_after_delegation_pauses_without_canceling_parts() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                jobs(db)
                    .update_one(store::local(&row), doc! {"$set":{"has_children":true}})
                    .await
                    .unwrap();
                refresh::complete(db, &thread).await;
                let current = store::owned(db, &row).await.unwrap();
                remote::settle(&state, db, &current, Some("access_lost"))
                    .await
                    .unwrap();
                assert!(stub.finish_paths.lock().unwrap()[0].ends_with("/pause"));
                assert!(
                    jobs(db)
                        .find_one(
                            doc! {"_id":&row.id,"restart_pause":true,"reason":"restart_required"}
                        )
                        .await
                        .unwrap()
                        .is_some()
                );
                assert!(store::acquire(db, &row.runtime_id).await.unwrap().is_none());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn specialist_request_waits_without_stopping_the_running_turn() {
    for confirm in [Some(true), Some(false), None] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let s = crate::services::assistant_workspaces::setup::requests::Sharing::live()
                        .await;
                    let state = s.state();
                    let db = &state.db;
                    let driver = Driver::default();
                    let (held, session) = ready(state).await;
                    let (row, thread) = start(state, &driver, &held, &session).await;
                    response(db, &thread).await;
                    let request = s.propose_wider_access().await;
                    let turn = row.turn_id.as_deref().unwrap();
                    turn::watch(db, &thread, turn).await.unwrap();
                    assert!(check_turn(db, &thread).await.is_err());
                    let (signal, mut wake) = broadcast::channel(1);
                    let (_lease, current) = tokio::sync::watch::channel(session);
                    let mut run = Box::pin(execute(
                        state,
                        db,
                        store::owned(db, &row).await.unwrap(),
                        &driver,
                        &mut wake,
                        current,
                    ));
                    assert!(
                        tokio::time::timeout(Duration::from_millis(200), &mut run)
                            .await
                            .is_err()
                    );
                    if let Some(ok) = confirm {
                        s.register(&request, ok).await;
                    } else {
                        s.replace(&request).await;
                    }
                    turn::watch(db, &thread, turn).await.unwrap();
                    check_turn(db, &thread).await.unwrap();
                    refresh::complete(db, &thread).await;
                    signal.send(()).unwrap();
                    tokio::time::timeout(Duration::from_secs(10), run)
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(driver.starts.load(SeqCst), 1);
                    assert_eq!(
                        s.service.worker.finishes.lock().unwrap()[0].1["result"]["summary"],
                        "Finished"
                    );
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

#[tokio::test]
async fn specialist_request_keeps_a_result_finished_during_registration() {
    for confirmed in [true, false] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let s = crate::services::assistant_workspaces::setup::requests::Sharing::live()
                        .await;
                    let state = s.state();
                    let db = &state.db;
                    let (held, session) = ready(state).await;
                    let (row, thread) = start(state, &Driver::default(), &held, &session).await;
                    response(db, &thread).await;
                    let request = s.propose_wider_access().await;
                    refresh::complete(db, &thread).await;
                    assert!(s.service.worker.finishes.lock().unwrap().is_empty());
                    s.register(&request, confirmed).await;
                    remote::settle(state, db, &store::owned(db, &row).await.unwrap(), None)
                        .await
                        .unwrap();
                    assert_eq!(
                        s.service.worker.finishes.lock().unwrap()[0].1["result"]["summary"],
                        "Finished"
                    );
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

use super::super::parents::{Keeper, Step, Wait};
use super::*;
use crate::models::guild_link;
use crate::services::security_readiness_service as readiness;
use crate::test_utils::test_auth_user;

// Distinct agents with settled drafts and outstanding parts. Start from the
// durable rows that another replica leaves when handing its leases back.
async fn parents(state: &AppState, count: usize) {
    let db = &state.db;
    let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
    let original = shares
        .find_one(doc! {"status":"active"})
        .await
        .unwrap()
        .unwrap();
    let owner = original.get_str("user_id").unwrap();
    let runtime = &state.guild.as_ref().unwrap().runtime_id;
    let now = DateTime::now();
    for n in 100..100 + count {
        let mut share = original.clone();
        let agent = Uuid::new_v4().to_string();
        let remote = format!("agt_{n:026}");
        let item = format!("wrk_{n:026}");
        let key = Uuid::new_v4().to_string();
        db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .insert_one(
                doc! {"_id":&agent,"user_id":owner,"kind":"specialist","name":format!("lead-{n}")},
            )
            .await
            .unwrap();
        share.extend(doc! {"_id":&agent,"agent_id":&agent,"remote_id":&remote});
        shares.insert_one(share).await.unwrap();
        db.collection::<Document>(COLLECTION_NAME).insert_one(doc!{
            "_id":&key,"runtime_id":runtime,"workspace_id":id("wsp"),"agent_id":&agent,
            "remote_id":&remote,"item":&item,"root":&item,"user_id":owner,"generation":1_i64,
            "offer":1_i64,"sequence":1_i64,"event_id":&key,"created_at":now,"epoch":1_i64,
            "run_id":format!("run_{n:026}"),"fence":1_i64,"phase":"settled","active":true,
            "sent_at":now,"admitted_at":now,"deadline":DateTime::from_chrono(Utc::now()+limits::CHILD_WAIT),
            "conversation_id":&key,"turn_id":&key,"has_children":true,"round":0,
            "synthesis_due_at":now,"lease_until":null
        }).await.unwrap();
        let held = jobs(db).find_one(doc! {"_id":&key}).await.unwrap().unwrap();
        assert!(store::share(db, &held).await.unwrap().is_some());
        db.collection::<Document>(guild_link::COLLECTION_NAME)
            .insert_one(doc! {
                "_id":&key,"runtime_id":runtime,"workspace_id":id("wsp"),"agent_id":&agent,
                "remote_id":&remote,"user_id":owner,"generation":1_i64,"member_id":id("mem"),
                "conversation_id":&key,"turn_id":&key,"phase":"linked","created_at":now,
                "creator_ref":&key,"creator_hash":&key,"operation":&key,"digest":&key,
                "target":id("agt"),"credential_id":&key,"item":format!("wrk_{:026}",n+1000),
                "parent":{"run":&key,"item":&item,"depth":0,"round":0}
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn workspace_waiting_parents_leave_room_for_a_fresh_offer() {
    let (state, _, stub, server) = registration::TEST_READY
        .scope((), guild::sync::tests::fixture())
        .await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let count = limits::MAX_WORKERS + 1;
    parents(&state, count).await;
    offer(&state).await;
    let driver = Arc::new(Driver::default());
    super::super::spawn(state.clone(), driver.clone());
    tokio::time::timeout(Duration::from_secs(10), driver.started.notified())
        .await
        .expect("settled parents occupied all workers");
    let row = jobs(db)
        .find_one(doc! {"phase":"running"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.item, id("wrk"));
    assert_eq!(driver.starts.load(SeqCst), 1);
    let thread = engine::get(db, &row.user_id, row.conversation_id.as_ref().unwrap())
        .await
        .unwrap();
    refresh::complete(db, &thread).await;
    let _ = state.guild.as_ref().unwrap().wake.send(());
    tokio::time::timeout(Duration::from_secs(10), async {
        while stub.beats.load(SeqCst) < count + 1 || stub.finishes.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    state.shutdown.begin_drain().unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while jobs(db)
            .count_documents(doc! {"phase":"settled","lease_until":null})
            .await
            .unwrap()
            != count as u64
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"phase":"settled","active":true,"lease_until":null})
            .await
            .unwrap(),
        count as u64
    );
    assert_eq!(stub.claims.lock().unwrap().len(), 1);
    server.abort();
    db.drop().await.unwrap();
}

async fn park(state: &AppState, driver: &Driver) -> (Run, remote::Session, Wait) {
    let db = &state.db;
    let (held, session) = ready(state).await;
    let (row, thread) = start(state, driver, &held, &session).await;
    response(db, &thread).await;
    Box::pin(requester::create::reserve(state, &thread, rounds::part(1)))
        .await
        .unwrap();
    modes::finish_model(db, &thread, "Waiting").await;
    let (_tx, current) = tokio::sync::watch::channel(session.clone());
    let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
    let wait = Box::pin(execute(
        state,
        db,
        store::owned(db, &row).await.unwrap(),
        driver,
        &mut wake,
        current,
    ))
    .await
    .unwrap()
    .unwrap();
    let draft = store::owned(db, &row).await.unwrap();
    (draft, session, wait)
}

#[tokio::test]
async fn workspace_waiting_for_a_part_frees_the_agent_for_another_goal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, _, server) = guild::sync::tests::fixture().await;
                let (draft, _, _) = park(&state, &Driver::default()).await;
                let mut next = work();
                next["id"] = json!(format!("wrk_{:026}", 2));
                next["root_id"] = next["id"].clone();
                push(
                    &state,
                    2,
                    "work_item.offered",
                    json!({"work_item":next,"offer":1,"candidates":[party()]}),
                )
                .await;
                let offer = acquire(&state).await;
                assert_eq!(offer.agent_id, draft.agent_id);
                assert_ne!(offer.item, draft.item);
                let reserved = store::reserve(&state.db, &offer)
                    .await
                    .unwrap()
                    .expect("the second goal should be reserved while the first waits for a part");
                assert_eq!(reserved.phase, "claiming");
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_parked_parent_obeys_stop_withdraw_disable_removal_revoke_and_deadline() {
    for cause in [
        "stop", "withdraw", "disabled", "removed", "revoked", "deadline",
    ] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let driver = Driver::default();
                    let (draft, _, mut wait) = park(&state, &driver).await;
                    assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
                    match cause {
                        "stop" => {
                            stub.stopped.store(true, SeqCst);
                            notice(&state, 2, true).await;
                        }
                        "withdraw" => registration::withdraw(
                            &state,
                            &test_auth_user(&owner),
                            &draft.agent_id,
                            draft.workspace_id.clone().try_into().unwrap(),
                            draft.generation,
                        )
                        .await
                        .unwrap(),
                        "disabled" => {
                            db.collection::<Document>(
                                crate::models::assistant_agent::COLLECTION_NAME,
                            )
                            .update_one(
                                doc! {"_id":&draft.agent_id},
                                doc! {"$currentDate":{"destroyed_at":true}},
                            )
                            .await
                            .unwrap();
                        }
                        "removed" => registration::departed(
                            db,
                            &draft.user_id,
                            &draft.workspace_id.clone().try_into().unwrap(),
                        )
                        .await
                        .unwrap(),
                        "revoked" => {
                            jobs(db)
                                .update_one(store::local(&draft), doc! {"$set":{"revoked":true}})
                                .await
                                .unwrap();
                        }
                        "deadline" => {
                            let old =
                                DateTime::from_chrono(Utc::now() - chrono::Duration::hours(25));
                            jobs(db)
                                .update_one(
                                    store::local(&draft),
                                    doc! {"$set":{"sent_at":old,"deadline":old}},
                                )
                                .await
                                .unwrap();
                        }
                        _ => unreachable!(),
                    }
                    assert!(
                        matches!(wait.check(&state, db).await.unwrap(), Step::Done),
                        "{cause}"
                    );
                    let end = jobs(db)
                        .find_one(doc! {"_id":&draft.id})
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(end.phase, "ended", "{cause}");
                    assert_eq!(
                        end.reason.as_deref(),
                        Some(match cause {
                            "stop" | "revoked" => "lost",
                            "deadline" => "timeout",
                            _ => "restart_required",
                        }),
                        "{cause}"
                    );
                    assert_eq!(driver.starts.load(SeqCst), 1);
                    assert!(stub.created.lock().unwrap().is_empty());
                    assert!(
                        stub.finishes
                            .lock()
                            .unwrap()
                            .iter()
                            .all(|(_, v)| v.get("result").is_none())
                    );
                    server.abort();
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

#[tokio::test]
async fn workspace_parked_parent_takeover_fences_the_old_epoch_and_keeps_the_refusal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (draft, _, mut old) = park(&state, &driver).await;
                assert!(matches!(old.check(&state, db).await.unwrap(), Step::Sleep));
                assert!(
                    store::acquire(db, &draft.runtime_id)
                        .await
                        .unwrap()
                        .is_none()
                );
                jobs(db)
                    .update_one(
                        store::local(&draft),
                        doc! {"$currentDate":{"lease_until":true,"synthesis_due_at":true}},
                    )
                    .await
                    .unwrap();
                let next = store::take(db, &draft.runtime_id, true)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(next.epoch, draft.epoch + 1);
                assert_eq!((&next.run_id, next.fence), (&draft.run_id, draft.fence));
                assert!(matches!(old.check(&state, db).await.unwrap(), Step::Done));
                assert!(store::renew(db, &draft).await.is_err());
                assert!(turn::latch(db, &draft, "timeout").await.is_err());
                let mut keeper = Keeper::new(&state, db);
                keeper.push(Wait::new(&next, None));
                stub.stopped_target.store(true, SeqCst);
                let child = requester::acquire(db, &draft.runtime_id)
                    .await
                    .unwrap()
                    .unwrap();
                Box::pin(requester::drive(&state, db, child, &driver)).await;
                // No process worker is free. Still confirm W9 and put the
                // refusal into the line, without starting a turn.
                tokio::select! {
                    _ = keeper.next(false) => panic!("worker pool full"),
                    done = tokio::time::timeout(Duration::from_secs(5), async {
                        while jobs(db).find_one(doc!{"_id":&next.id,"synthesis_wait.epoch":next.epoch})
                            .await.unwrap().is_none() {
                            tokio::task::yield_now().await;
                        }
                    }) => done.unwrap(),
                }
                assert_eq!(driver.starts.load(SeqCst),1);
                let (due, session) =
                    tokio::time::timeout(Duration::from_secs(5), keeper.next(true))
                        .await
                        .unwrap();
                assert_eq!(due.epoch, next.epoch);
                assert_eq!(stub.beats.load(SeqCst), 2);
                assert!(stub.created.lock().unwrap().is_empty());
                assert!(
                    Box::pin(requester::resume(&state, db, &due, &driver, None))
                        .await
                        .unwrap()
                );
                assert!(driver.reports.lock().unwrap()[1].contains("creation_refused"));
                assert_eq!(driver.starts.load(SeqCst), 2);
                assert_eq!(stub.claims.lock().unwrap().len(), 1);
                assert_eq!(
                    session.held.run_id.as_str(),
                    draft.run_id.as_deref().unwrap()
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_requester_correction_wakes_once_and_carries_pending_work_into_the_next_round() {
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let driver=Driver::default();
        let (draft,session,mut wait)=park(&state,&driver).await;
        assert!(matches!(wait.check(&state,db).await.unwrap(),Step::Sleep));
        guidance(&state).await;
        guidance(&state).await;
        let Step::Start(row)=wait.check(&state,db).await.unwrap() else {panic!("missed correction")};
        let mut wake=state.guild.as_ref().unwrap().wake.subscribe();
        let (_tx,current)=tokio::sync::watch::channel(session.clone());
        tokio::select!{
            result=Box::pin(execute(&state,db,*row,&driver,&mut wake,current))=>panic!("no correction, error {}",result.is_err()),
            started=tokio::time::timeout(Duration::from_secs(5),driver.started.notified())=>started.unwrap()
        }
        let active=store::owned(db,&draft).await.unwrap();
        assert_eq!(active.round,1);
        assert!(active.has_children);
        assert_eq!(active.delivered,vec![id("gdn")]);
        let report=driver.reports.lock().unwrap()[1].clone();
        assert!(report.contains("Additional data") && report.contains("still_pending") && report.contains("requester"));
        assert_eq!(stub.taken.load(SeqCst),0);
        let thread=engine::get(db,&draft.user_id,draft.conversation_id.as_ref().unwrap()).await.unwrap();
        response(db,&thread).await;
        modes::finish_model(db,&thread,"Waiting for the part").await;
        let draft=store::owned(db,&draft).await.unwrap();
        let mut wait=Wait::new(&draft,Some(session));
        assert!(matches!(wait.check(&state,db).await.unwrap(),Step::Sleep));
        assert_eq!(stub.taken.load(SeqCst),1);
        let job=requester::acquire(db,&draft.runtime_id).await.unwrap().unwrap();
        assert_eq!(job.parent.as_ref().unwrap().round,1);
        stub.stopped_target.store(true,SeqCst);
        Box::pin(requester::drive(&state,db,job,&driver)).await;
        assert!(matches!(wait.check(&state,db).await.unwrap(),Step::Start(_)));
        assert!(Box::pin(requester::resume(&state,db,&draft,&driver,None)).await.unwrap());
        assert_eq!(driver.starts.load(SeqCst),3);
        assert!(!driver.reports.lock().unwrap()[2].contains("Additional data"));
        assert_eq!(stub.taken.load(SeqCst),1);
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

use super::super::parents::{Keeper, Step, Wait};
use super::*;
use crate::models::guild_link::{self, Link};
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

pub(super) async fn park(state: &AppState, driver: &Driver) -> (Run, remote::Session, Wait) {
    park_claim(state, driver, ready(state).await).await
}

async fn park_claim(
    state: &AppState,
    driver: &Driver,
    (held, session): (Run, remote::Session),
) -> (Run, remote::Session, Wait) {
    let db = &state.db;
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

async fn another_offer(state: &AppState, stub: &Remote, workspace: &str, n: u64) -> Run {
    let mut next = work();
    next["id"] = json!(format!("wrk_{n:026}"));
    next["root_id"] = next["id"].clone();
    next["run_id"] = json!(format!("run_{n:026}"));
    next["workspace_id"] = json!(workspace);
    stub.goals.lock().unwrap().push(next.clone());
    push(
        state,
        n,
        "work_item.offered",
        json!({"work_item":next,"offer":1,"candidates":[party()]}),
    )
    .await;
    acquire(state).await
}

pub(super) async fn claim_goal(
    state: &AppState,
    stub: &Remote,
    workspace: &str,
    n: u64,
) -> (Run, remote::Session) {
    let db = &state.db;
    let offer = another_offer(state, stub, workspace, n).await;
    let reserved = store::reserve(db, &offer).await.unwrap().unwrap();
    let directory = Directory::connect(state).await.ok().unwrap();
    let claim = remote::claim(state, db, &reserved, &directory)
        .await
        .unwrap()
        .unwrap();
    let session = remote::Session::resume(state, db, &claim)
        .await
        .unwrap()
        .unwrap();
    (claim, session)
}

pub(super) async fn complete_part(state: &AppState, stub: &Remote, workspace: &str, n: u64) {
    move_part(state, stub, workspace, n, 3, "completed").await;
}

async fn move_part(
    state: &AppState,
    stub: &Remote,
    workspace: &str,
    n: u64,
    revision: i64,
    status: &str,
) {
    let mut part = stub.stored.lock().unwrap().values().next().unwrap().clone();
    part["revision"] = json!(revision);
    part["status"] = json!(status);
    part["result"] = json!({"summary":"Part complete"});
    stub.ask_data.lock().unwrap().insert(
        format!(
            "/v1/workspaces/{workspace}/work-items/{}",
            part["id"].as_str().unwrap()
        ),
        part.clone(),
    );
    push(
        state,
        n,
        "work_item.moved",
        json!({"work_item":part,"from":"working","cause":"submit"}),
    )
    .await;
}

#[tokio::test]
async fn workspace_second_goal_waits_until_the_registration_allows_it() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (first, _, _) = park(&state, &driver).await;
                let taken = stub.taken.load(SeqCst);
                let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
                let offer = another_offer(&state, &stub, &first.workspace_id, 2).await;
                stub.max_concurrent_runs.store(1, SeqCst);
                Box::pin(drive(&state, db, offer.clone(), &driver, &mut wake))
                    .await
                    .unwrap();
                let waiting = store::owned(db, &offer).await;
                assert!(waiting.is_err(), "the lease goes back until the next look");
                let row = jobs(db)
                    .find_one(doc! {"_id":&offer.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(row.phase, "offered");
                assert!(row.run_id.is_none() && row.reason.is_none());
                assert_eq!(stub.taken.load(SeqCst), taken);

                jobs(db)
                    .update_one(
                        doc! {"_id":&offer.id},
                        doc! {"$currentDate":{"due_at":true}},
                    )
                    .await
                    .unwrap();
                stub.max_concurrent_runs.store(20, SeqCst);
                let retry = acquire(&state).await;
                assert_eq!(retry.id, offer.id);
                let (eligible, fits) = remote::eligible_offer(
                    db,
                    &retry,
                    &Directory::connect(&state).await.ok().unwrap(),
                )
                .await
                .unwrap();
                assert!(matches!(eligible, remote::Eligibility::Ready) && fits);
                assert!(store::reserve(db, &retry).await.unwrap().is_some());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_waiting_for_a_part_frees_the_agent_for_another_goal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let (draft, _, _) = park(&state, &Driver::default()).await;
                let offer = another_offer(&state, &stub, &draft.workspace_id, 2).await;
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
        "stop", "cancel", "withdraw", "disabled", "removed", "revoked", "deadline",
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
                    let workspace = match cause {
                        "stop" | "withdraw" | "removed" => {
                            workspaces::second(&state, &owner, &draft.agent_id).await
                        }
                        _ => draft.workspace_id.clone(),
                    };
                    let claim = claim_goal(&state, &stub, &workspace, 2).await;
                    let (other, _, _) = park_claim(&state, &driver, claim).await;
                    let (held, session) = claim_goal(&state, &stub, &workspace, 3).await;
                    let (running, _) = start(&state, &driver, &held, &session).await;
                    assert_eq!(draft.agent_id, other.agent_id);
                    assert_eq!(draft.agent_id, running.agent_id);
                    match cause {
                        "stop" => {
                            stub.stopped.store(true, SeqCst);
                            notice(&state, 4, true).await;
                        }
                        "cancel" => {
                            let mut revoked = run(&draft.runtime_id);
                            revoked["state"] = json!("revoked");
                            let mut item = work();
                            item["status"] = json!("canceled");
                            push(
                                &state,
                                4,
                                "work_item.moved",
                                json!({"work_item":item,"run":revoked,"from":"working","cause":"cancel"}),
                            )
                            .await;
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
                            stub.finish_unavailable.store(true, SeqCst);
                            let old =
                                DateTime::from_chrono(
                                    Utc::now() - guild::limits::CHILD_WAIT - chrono::Duration::hours(1),
                                );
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
                    if cause == "deadline" {
                        jobs(db)
                            .update_one(doc! {"_id":&draft.id}, doc! {"$currentDate":{"due_at":true}})
                            .await
                            .unwrap();
                        let retry = acquire(&state).await;
                        assert_eq!(retry.id, draft.id);
                        assert_eq!(retry.phase, "finishing");
                        assert_eq!(retry.parked.as_ref(), Some(&draft.id));
                        remote::finish(&state, db, &retry).await.unwrap();
                    }
                    let end = jobs(db)
                        .find_one(doc! {"_id":&draft.id})
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(end.phase, "ended", "{cause}");
                    assert_eq!(
                        end.reason.as_deref(),
                        Some(match cause {
                            "stop" | "cancel" | "revoked" => "lost",
                            "deadline" => "timeout",
                            _ => "restart_required",
                        }),
                        "{cause}"
                    );
                    assert_eq!(end.parked.as_ref(), Some(&draft.id), "{cause}");
                    for survivor in [&other, &running] {
                        store::renew(db, survivor).await.unwrap();
                        let live = store::owned(db, survivor).await.unwrap();
                        assert_eq!(live.phase, survivor.phase, "{cause}");
                        assert_eq!(live.run_id, survivor.run_id, "{cause}");
                        assert_eq!(live.fence, survivor.fence, "{cause}");
                    }
                    assert_eq!(driver.starts.load(SeqCst), 3);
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

#[tokio::test]
async fn workspace_worker_accepts_both_published_limits_during_overlap() {
    let (state, _, stub, server) = registration::TEST_READY
        .scope((), guild::sync::tests::fixture())
        .await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::OPEN_GOALS_READINESS).await;
    let directory = Directory::connect(&state).await.ok().unwrap();
    offer(&state).await;
    let row = acquire(&state).await;
    for limit in [1, 20, 2] {
        stub.max_concurrent_runs.store(limit, SeqCst);
        let agent = remote::eligible(db, &row, &directory).await.unwrap();
        assert_eq!(matches!(agent, remote::Eligibility::Ready), limit != 2);
    }
    server.abort();
    readiness::stop_test_replica(db).await;
    db.drop().await.unwrap();
}

async fn specialist(db: &Database, owner: &str, coordinator: bool) {
    let workspaces = if coordinator { vec![id("wsp")] } else { vec![] };
    db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"user_id":owner,"kind":"nyxbot"},
            doc! {"$set":{"kind":"specialist","name":"atlas","access_mode_override":"autopilot",
            "coordinator_workspaces":workspaces}},
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn workspace_coordinator_returns_with_results_while_other_goals_run() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                specialist(db, &owner, true).await;
                *stub.coordinator.lock().unwrap() = Some(id("agt"));
                slots::limit(db, &owner, 1).await;
                let driver = Driver::default();
                let (draft, _, mut wait) = park(&state, &driver).await;
                assert_eq!(draft.parked.as_ref(), Some(&draft.id));
                let step = async || {
                    let child = requester::acquire(db, &draft.runtime_id)
                        .await
                        .unwrap()
                        .unwrap();
                    Box::pin(requester::drive(&state, db, child, &driver)).await;
                };
                step().await;
                let (held, session) = claim_goal(&state, &stub, &draft.workspace_id, 10).await;
                let (other, thread) = start(&state, &driver, &held, &session).await;
                assert_eq!(other.parked, Some(format!("turn:{}", other.id)));
                // An older replica leaves its running turn unmarked.
                jobs(db)
                    .update_one(store::local(&other), doc! {"$unset":{"parked":1}})
                    .await
                    .unwrap();
                complete_part(&state, &stub, &draft.workspace_id, 11).await;
                step().await;
                assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
                assert!(
                    store::owned(db, &draft)
                        .await
                        .unwrap()
                        .synthesis_wait
                        .is_some()
                );

                let offer = another_offer(&state, &stub, &draft.workspace_id, 12).await;
                assert!(store::reserve(db, &offer).await.unwrap().is_none());
                // Without the appointment, the marked goal holds the only turn.
                slots::limit(db, &owner, 3).await;
                let agents =
                    db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME);
                let appointed = async |list: Vec<String>, change: Document| {
                    agents
                        .update_one(
                            doc! {"_id":&draft.agent_id},
                            doc! {"$set":{"coordinator_workspaces":list}},
                        )
                        .await
                        .unwrap();
                    jobs(db)
                        .update_one(store::local(&other), change)
                        .await
                        .unwrap();
                };
                appointed(
                    vec![],
                    doc! {"$set":{"parked":format!("turn:{}", other.id)}},
                )
                .await;
                assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
                appointed(vec![id("wsp")], doc! {"$unset":{"parked":1}}).await;
                // Both the older parent and the waiting offer now fit.
                let retry = acquire(&state).await;
                assert_eq!(retry.id, offer.id);
                assert!(store::reserve(db, &retry).await.unwrap().is_some());
                let Step::Start(ready) = wait.check(&state, db).await.unwrap() else {
                    panic!("the coordinator has a free place");
                };
                assert!(
                    Box::pin(requester::resume(&state, db, &ready, &driver, None))
                        .await
                        .unwrap()
                );
                let resumed = store::owned(db, &draft).await.unwrap();
                assert_eq!(resumed.phase, "running");
                assert_eq!(resumed.parked, Some(format!("turn:{}", draft.id)));
                assert!(resumed.synthesis_wait.is_none());
                assert!(
                    driver
                        .reports
                        .lock()
                        .unwrap()
                        .last()
                        .unwrap()
                        .contains("Part complete")
                );
                check_turn(db, &thread).await.unwrap();
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_goal_waits_for_an_ended_part_that_was_started_again() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                slots::limit(db, &owner, 1).await;
                let driver = Driver::default();
                let (draft, session, mut wait) = park(&state, &driver).await;
                let step = async || {
                    let child = requester::acquire(db, &draft.runtime_id)
                        .await
                        .unwrap()
                        .unwrap();
                    Box::pin(requester::drive(&state, db, child, &driver)).await;
                };
                let link = async || {
                    db.collection::<Link>(guild_link::COLLECTION_NAME)
                        .find_one(doc! {"parent.run":&draft.id})
                        .await
                        .unwrap()
                        .unwrap()
                };
                let moved = async |n, revision, status| {
                    move_part(&state, &stub, &draft.workspace_id, n, revision, status).await;
                };
                step().await;
                moved(11, 3, "failed").await;
                step().await;
                let ended = link().await;
                assert!(ended.terminal);

                moved(12, 4, "queued").await;
                let Step::Start(ready) = wait.check(&state, db).await.unwrap() else {
                    panic!("the part had ended");
                };
                assert!(
                    !Box::pin(requester::resume(&state, db, &ready, &driver, None))
                        .await
                        .unwrap()
                );
                let open = link().await;
                assert!(!open.terminal);
                let mut wait = Wait::new(&ready, Some(session));
                assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
                assert_eq!(driver.starts.load(SeqCst), 1);

                // The next end can come before the mark is gone.
                requester::reopen(db, &open, false).await.unwrap();
                let again = link().await;
                assert!(again.terminal);
                assert_eq!(again.consumed.len(), ended.consumed.len());
                requester::reopen(db, &again, true).await.unwrap();

                moved(13, 5, "completed").await;
                let pending = link().await;
                requester::reopen(db, &pending, false).await.unwrap();
                assert!(!link().await.terminal, "its event already counts");
                step().await;
                let Step::Start(ready) = wait.check(&state, db).await.unwrap() else {
                    panic!("the part ended again");
                };
                assert!(
                    Box::pin(requester::resume(&state, db, &ready, &driver, None))
                        .await
                        .unwrap()
                );
                assert_eq!(driver.starts.load(SeqCst), 2);
                assert!(driver.reports.lock().unwrap()[1].contains("Part complete"));
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_returning_goal_waits_for_its_agent_then_precedes_older_offers() {
    use guild::capacity::{Surface, annotate};

    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                specialist(db, &owner, false).await;
                slots::limit(db, &owner, 2).await;
                let driver = Driver::default();
                let (draft, _, mut wait) = park(&state, &driver).await;
                let step = async || {
                    let child = requester::acquire(db, &draft.runtime_id)
                        .await
                        .unwrap()
                        .unwrap();
                    Box::pin(requester::drive(&state, db, child, &driver)).await;
                };
                step().await;
                let (held, session) = claim_goal(&state, &stub, &draft.workspace_id, 10).await;
                let (running, thread) = start(&state, &driver, &held, &session).await;
                let third = another_offer(&state, &stub, &draft.workspace_id, 11).await;
                assert!(store::reserve(db, &third).await.unwrap().is_none());
                assert_eq!(
                    jobs(db)
                        .count_documents(doc! {"_id":&third.id,"local_wait.reason":"busy"})
                        .await
                        .unwrap(),
                    1
                );
                let mut page = json!({"id":third.item,"status":"queued","assignee":party()});
                annotate(
                    &state,
                    &draft.workspace_id,
                    Some(&owner),
                    Surface::Item,
                    &mut page,
                )
                .await
                .unwrap();
                assert_eq!(page["local_wait"], json!({"work":"start","reason":"busy"}));

                complete_part(&state, &stub, &draft.workspace_id, 12).await;
                step().await;
                assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
                let queued = store::owned(db, &draft).await.unwrap();
                assert!(queued.synthesis_wait.is_some());
                assert!(!store::synthesis_turn(db, &queued).await.unwrap());
                assert!(matches!(
                    Box::pin(requester::resume(&state, db, &queued, &driver, None)).await,
                    Err(AppError::AssistantTurnActive)
                ));

                slots::offer(db, &draft, "other", "other").await;
                let other = store::reserve(db, &acquire(&state).await)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(other.item, "other");
                store::end(db, &other, "submitted").await.unwrap();
                jobs(db)
                    .update_one(store::local(&running), doc! {"$set":{"has_children":true}})
                    .await
                    .unwrap();
                modes::finish_model(db, &thread, "Waiting").await;
                jobs(db)
                    .update_one(
                        doc! {"_id":&third.id},
                        doc! {"$currentDate":{"due_at":true}},
                    )
                    .await
                    .unwrap();
                let retry = acquire(&state).await;
                assert_eq!(retry.id, third.id);
                assert!(store::reserve(db, &retry).await.unwrap().is_none());
                slots::limit(db, &owner, 1).await;
                assert!(matches!(
                    wait.check(&state, db).await.unwrap(),
                    Step::Start(_)
                ));
                assert!(
                    Box::pin(requester::resume(&state, db, &queued, &driver, None))
                        .await
                        .unwrap()
                );
                let resumed = store::owned(db, &queued).await.unwrap();
                assert_eq!(resumed.phase, "running");
                assert!(resumed.parked.is_none() && resumed.synthesis_wait.is_none());
                assert!(
                    driver
                        .reports
                        .lock()
                        .unwrap()
                        .last()
                        .unwrap()
                        .contains("Part complete")
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_restart_renews_both_waiting_goals_and_resumes_each_once() {
    registration::TEST_READY.scope((), Box::pin(async {
        let (state, _, stub, server) = guild::sync::tests::fixture().await;
        let db = &state.db;
        let driver = Driver::default();
        let (first, _, mut old_first) = park(&state, &driver).await;
        let second = claim_goal(&state, &stub, &first.workspace_id, 2).await;
        let (second, _, mut old_second) = park_claim(&state, &driver, second).await;
        assert_eq!(first.agent_id, second.agent_id);
        assert_ne!(first.run_id, second.run_id);
        let runtime = &first.runtime_id;
        let beats = stub.beats.load(SeqCst);
        let expired = DateTime::from_millis(1);
        jobs(db).update_many(doc! {"phase":"settled","agent_id":&first.agent_id},
            doc! {"$set":{"lease_until":expired,"synthesis_due_at":expired,"remote_until":expired}}).await.unwrap();
        let mut keeper = Keeper::new(&state, db);
        for _ in 0..2 {
            let next = store::take(db, runtime, true).await.unwrap().unwrap();
            let prior = if next.id == first.id { &first } else { &second };
            assert_eq!(next.id, prior.id);
            assert_eq!(next.epoch, prior.epoch + 1);
            assert_eq!((&next.run_id, next.fence), (&prior.run_id, prior.fence));
            keeper.push(Wait::new(&next, None));
        }
        for (old, row) in [(&mut old_first, &first), (&mut old_second, &second)] {
            assert!(matches!(old.check(&state, db).await.unwrap(), Step::Done));
            assert!(store::renew(db, row).await.is_err());
        }
        tokio::select! {
            _ = keeper.next(false) => panic!("no worker is free"),
            done = tokio::time::timeout(Duration::from_secs(10), async {
                while jobs(db).count_documents(doc! {"agent_id":&first.agent_id,"active":true,
                    "$expr":{"$and":[{"$gt":["$remote_until","$$NOW"]},{"$gt":["$lease_until","$$NOW"]}]}}).await.unwrap() != 2 {
                    tokio::task::yield_now().await;
                }
            }) => done.unwrap(),
        }
        assert_eq!(stub.beats.load(SeqCst), beats + 2);
        stub.stopped_target.store(true, SeqCst);
        for _ in 0..2 {
            let child = requester::acquire(db, runtime).await.unwrap().unwrap();
            Box::pin(requester::drive(&state, db, child, &driver)).await;
        }
        keeper.wake();
        let mut remaining = vec![first.id, second.id];
        for _ in 0..2 {
            let (due, session) = tokio::time::timeout(Duration::from_secs(10), keeper.next(true)).await.unwrap();
            assert_eq!(session.held.run_id.as_str(), due.run_id.as_deref().unwrap());
            let index = remaining.iter().position(|id| *id == due.id).unwrap();
            remaining.remove(index);
            assert!(Box::pin(requester::resume(&state, db, &due, &driver, None)).await.unwrap());
            let active = store::owned(db, &due).await.unwrap();
            assert_eq!(active.round, 1);
            assert_eq!(active.phase, "running");
            assert_eq!(active.parked, Some(format!("turn:{}", active.id)));
            let thread = engine::get(db, &active.user_id, active.conversation_id.as_deref().unwrap()).await.unwrap();
            response(db, &thread).await;
            modes::finish_model(db, &thread, "Resolved").await;
            remote::settle(&state, db, &store::owned(db, &due).await.unwrap(), None).await.unwrap();
            keeper.wake();
        }
        assert_eq!(driver.starts.load(SeqCst), 4);
        assert_eq!(stub.claims.lock().unwrap().len(), 2);
        assert_eq!(jobs(db).count_documents(doc! {"phase":"ended","reason":"submitted"}).await.unwrap(), 2);
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_returning_goal_and_offer_recheck_the_turn_in_both_orders() {
    for offer_first in [true, false] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    specialist(db, &owner, false).await;
                    slots::limit(db, &owner, 2).await;
                    let driver = Driver::default();
                    let (parent, _, mut wait) = park(&state, &driver).await;
                    let offer = another_offer(&state, &stub, &parent.workspace_id, 10).await;
                    assert!(!store::keeps_waiting(db, &offer).await.unwrap());
                    stub.stopped_target.store(true, SeqCst);
                    let child = requester::acquire(db, &parent.runtime_id)
                        .await
                        .unwrap()
                        .unwrap();
                    Box::pin(requester::drive(&state, db, child, &driver)).await;

                    if offer_first {
                        let reserved = store::reserve(db, &offer).await.unwrap().unwrap();
                        assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
                        let queued = store::owned(db, &parent).await.unwrap();
                        assert!(queued.synthesis_wait.is_some());
                        assert!(matches!(
                            Box::pin(requester::resume(&state, db, &queued, &driver, None)).await,
                            Err(AppError::AssistantTurnActive)
                        ));
                        assert_eq!(driver.starts.load(SeqCst), 1);
                        assert_eq!(
                            store::owned(db, &parent).await.unwrap().parked.as_ref(),
                            Some(&parent.id)
                        );
                        store::end(db, &reserved, "released").await.unwrap();
                    }

                    let Step::Start(ready) = wait.check(&state, db).await.unwrap() else {
                        panic!("the returning goal should have the turn");
                    };
                    let resume = Box::pin(requester::resume(&state, db, &ready, &driver, None));
                    if offer_first {
                        assert!(resume.await.unwrap());
                    } else {
                        let (reservation, started) =
                            tokio::join!(store::reserve(db, &offer), resume);
                        assert!(reservation.unwrap().is_none());
                        assert!(started.unwrap());
                        assert!(
                            jobs(db)
                                .find_one(doc! {"_id":&offer.id,"phase":"offered","active":false,
                                "local_wait.reason":"busy"})
                                .await
                                .unwrap()
                                .is_some()
                        );
                    }
                    let running = store::owned(db, &parent).await.unwrap();
                    assert_eq!(running.phase, "running");
                    assert_eq!(running.run_id, parent.run_id);
                    assert_eq!(running.fence, parent.fence);
                    assert!(running.parked.is_none() && running.synthesis_wait.is_none());
                    assert_eq!(driver.starts.load(SeqCst), 2);
                    assert_eq!(stub.claims.lock().unwrap().len(), 1);
                    assert_eq!(
                        jobs(db)
                            .count_documents(doc! {"agent_id":&parent.agent_id,
                            "active":true,"parked":{"$exists":false}})
                            .await
                            .unwrap(),
                        1
                    );
                    server.abort();
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

#[tokio::test]
async fn workspace_stop_fences_a_parked_goal_until_the_heartbeat_confirms_loss() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (parent, _, mut wait) = park(&state, &driver).await;
                let beats = stub.beats.load(SeqCst);
                stub.stopped.store(true, SeqCst);
                notice(&state, 2, true).await;
                let fenced = store::owned(db, &parent).await.unwrap();
                assert!(fenced.stop_check.is_some() && !fenced.revoked);
                assert_eq!(fenced.phase, "settled");
                assert_eq!(fenced.parked.as_ref(), Some(&parent.id));
                assert_eq!(fenced.run_id, parent.run_id);
                assert_eq!(fenced.fence, parent.fence);
                assert!(!store::synthesis_turn(db, &fenced).await.unwrap());
                assert_eq!(stub.beats.load(SeqCst), beats);

                assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Done));
                assert_eq!(stub.beats.load(SeqCst), beats + 1);
                assert!(
                    jobs(db)
                        .find_one(doc! {"_id":&parent.id,"phase":"ended","active":false,
                        "reason":"lost","revoked":true,"parked":&parent.id,"lease_until":null,
                        "synthesis_wait":null,"run_id":&parent.run_id,"fence":parent.fence})
                        .await
                        .unwrap()
                        .is_some()
                );
                assert!(stub.finishes.lock().unwrap().is_empty());
                assert_eq!(driver.starts.load(SeqCst), 1);
                assert_eq!(stub.claims.lock().unwrap().len(), 1);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn specialist_request_keeps_the_parent_waiting_for_its_parts() {
    for confirmed in [true, false] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let s = crate::services::assistant_workspaces::setup::requests::Sharing::live()
                        .await;
                    let state = s.state();
                    let db = &state.db;
                    let driver = Driver::default();
                    let (draft, _, mut wait) = park(state, &driver).await;
                    let step = async || {
                        let child = requester::acquire(db, &draft.runtime_id)
                            .await
                            .unwrap()
                            .unwrap();
                        Box::pin(requester::drive(state, db, child, &driver)).await;
                    };
                    step().await;
                    let request = s.propose_wider_access().await;
                    assert!(matches!(wait.check(state, db).await.unwrap(), Step::Sleep));
                    s.register(&request, confirmed).await;
                    complete_part(state, &s.service.worker, &draft.workspace_id, 11).await;
                    step().await;
                    assert!(matches!(
                        wait.check(state, db).await.unwrap(),
                        Step::Start(_)
                    ));
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

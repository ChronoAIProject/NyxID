use super::*;
use crate::{services::assistant_nyxagent_runtime, test_utils::test_auth_user};
use tokio::time::timeout;

#[derive(Clone, Copy, PartialEq)]
enum Event {
    Rename,
    Connection,
    Complete,
    Retry,
    Replay,
}

async fn connection(db: &Database, row: &Run) {
    let mut tx = db.client().start_session().await.unwrap();
    guild::sync::workspace_changed(db, &mut tx, &row.runtime_id, &row.workspace_id)
        .await
        .unwrap();
}

async fn complete(db: &Database, thread: &AssistantConversation) {
    Box::pin(engine::finish_turn(
        db,
        thread,
        &thread.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &engine::TurnResult {
            text: "Finished".into(),
            session_id: None,
            response_id: None,
            error: None,
        },
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn organization_rename_and_connection_refresh_keep_the_turn_after_a_read() {
    for event in [Event::Rename, Event::Connection, Event::Replay] {
        registration::TEST_READY
            .scope((), Box::pin(exercise(event, false, true)))
            .await;
    }
}

async fn exercise(event: Event, withdraw: bool, org: bool) {
    let (state, owner, stub, server) = if org {
        organization::fixture().await
    } else {
        guild::sync::tests::fixture().await
    };
    let db = &state.db;
    let driver = Driver::default();
    let agents = db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME);
    if !org && event == Event::Rename {
        agents
            .update_one(doc! {}, doc! {"$set":{"kind":"specialist","name":"atlas"}})
            .await
            .unwrap();
    }
    let (held, session) = ready(&state).await;
    let (row, thread) = start(&state, &driver, &held, &session).await;
    response(db, &thread).await;
    if org {
        super::execution::read_action(db, &thread, true).await;
    }
    let finished = matches!(event, Event::Complete | Event::Replay);
    if finished {
        complete(db, &thread).await;
    }
    if event == Event::Replay {
        stub.finish_unavailable.store(true, SeqCst);
        remote::settle(&state, db, &store::owned(db, &row).await.unwrap(), None)
            .await
            .unwrap();
    }
    if event == Event::Rename {
        agents
            .update_one(doc! {"_id":&row.agent_id}, doc! {"$set":{"name":"renamed"}})
            .await
            .unwrap();
        guild::sync::agent_changed(db, &row.agent_id).await.unwrap();
    } else {
        connection(db, &row).await;
    }
    if event == Event::Retry {
        *stub.fail_read.lock().unwrap() = Some(("/connections".into(), 503));
        assert!(guild::sync::one(&state, &row.runtime_id).await.unwrap());
        assert!(
            db.collection::<Share>(guild_share::COLLECTION_NAME)
                .find_one(doc! {"agent_id":&row.agent_id,"status":"retrying"})
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(store::refreshing(db, &row).await.unwrap());
    let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
    let resolve = async {
        if withdraw {
            registration::withdraw(
                &state,
                &test_auth_user(&owner),
                &row.agent_id,
                row.workspace_id.clone().try_into().unwrap(),
                row.generation,
            )
            .await
            .unwrap();
        } else {
            shares
                .update_one(doc! {}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            assert!(guild::sync::one(&state, &row.runtime_id).await.unwrap());
            assert!(store::share(db, &row).await.unwrap().is_some());
        }
    };
    if event == Event::Replay {
        let retry = async || {
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            let replay = acquire(&state).await;
            assert_eq!(replay.phase, "finishing");
            remote::finish(&state, db, &replay).await.unwrap();
        };
        let before = stub.beats.load(SeqCst);
        retry().await;
        assert!(stub.beats.load(SeqCst) > before);
        assert_eq!(stub.finishes.lock().unwrap().len(), 1);
        resolve.await;
        retry().await;
    } else {
        let (signal, mut wake) = broadcast::channel(1);
        let (_lease, current) = tokio::sync::watch::channel(session);
        let mut run = Box::pin(execute(&state, db, held, &driver, &mut wake, current));
        assert!(timeout(Duration::from_millis(200), &mut run).await.is_err());
        if !finished {
            assert!(check_turn(db, &thread).await.is_err());
            assert!(
                timeout(
                    Duration::from_millis(300),
                    Box::pin(assistant_nyxagent_runtime::watch_stop(
                        &state,
                        &thread,
                        row.turn_id.as_deref().unwrap()
                    ))
                )
                .await
                .is_err()
            );
            if !withdraw && !org {
                complete(db, &thread).await;
            }
        }
        assert!(stub.finishes.lock().unwrap().is_empty());
        resolve.await;
        if org {
            complete(db, &thread).await;
        }
        signal.send(()).unwrap();
        timeout(Duration::from_secs(10), run)
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(driver.starts.load(SeqCst), 1);
    let last = jobs(db)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last.phase, "ended");
    let replay = usize::from(event == Event::Replay);
    {
        let attempts = stub.finishes.lock().unwrap();
        if withdraw {
            assert_eq!(attempts.len(), 1);
            if replay == 0 {
                assert_eq!(attempts[0].1["failure"]["code"], "access_lost");
            } else {
                assert_eq!(last.reason.as_deref(), Some("authority_lost"));
            }
        } else {
            assert_eq!(attempts.len(), replay + 1);
            assert_eq!(last.reason.as_deref(), Some("submitted"));
            assert_eq!(attempts[replay].1["result"]["summary"], "Finished");
            assert_eq!(attempts[0], attempts[replay]);
        }
    }
    server.abort();
    db.drop().await.unwrap();
}

async fn check(event: Event) {
    for withdraw in [false, true] {
        registration::TEST_READY
            .scope((), Box::pin(exercise(event, withdraw, false)))
            .await;
    }
}

#[tokio::test]
async fn rename_during_a_turn() {
    check(Event::Rename).await
}
#[tokio::test]
async fn connection_event_during_a_turn() {
    check(Event::Connection).await
}
#[tokio::test]
async fn connection_event_before_delivery() {
    check(Event::Complete).await
}
#[tokio::test]
async fn failed_directory_read_during_a_turn() {
    check(Event::Retry).await
}
#[tokio::test]
async fn uncertain_delivery_renews_the_lease_until_refresh_finishes() {
    check(Event::Replay).await
}

#[tokio::test]
async fn refreshing_does_not_hide_an_ended_choice_or_a_run_deadline() {
    let check = async {
        let (state, _, stub, server) = guild::sync::tests::fixture().await;
        let db = &state.db;
        let (held, session) = ready(&state).await;
        let driver = Driver::default();
        let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
        connection(db, &held).await;
        assert!(store::share(db, &held).await.unwrap().is_none());
        assert!(store::observed(db, &held).await.unwrap().is_some());
        let original = shares.find_one(doc! {}).await.unwrap().unwrap();
        for gone in [
            doc! {"status":"blocked"},
            doc! {"status":"disabled"},
            doc! {"status":"archived"},
            doc! {"generation":held.generation+1},
            doc! {"observed_generation":null},
            doc! {"desired":false},
            doc! {"ended_generation":held.generation},
        ] {
            shares
                .update_one(doc! {}, doc! {"$set":gone})
                .await
                .unwrap();
            assert!(store::observed(db, &held).await.unwrap().is_none());
            shares.replace_one(doc! {}, &original).await.unwrap();
        }
        let agents = db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME);
        agents
            .update_one(
                doc! {"_id":&held.agent_id},
                doc! {"$currentDate":{"destroyed_at":true}},
            )
            .await
            .unwrap();
        assert!(store::observed(db, &held).await.unwrap().is_none());
        agents
            .update_one(
                doc! {"_id":&held.agent_id},
                doc! {"$unset":{"destroyed_at":1}},
            )
            .await
            .unwrap();
        let (_lease, current) = tokio::sync::watch::channel(session);
        let (signal, mut wake) = broadcast::channel(1);
        let mut run = Box::pin(execute(
            &state,
            db,
            held.clone(),
            &driver,
            &mut wake,
            current,
        ));
        assert!(timeout(Duration::from_millis(200), &mut run).await.is_err());
        assert_eq!(driver.starts.load(SeqCst), 0);
        let old = DateTime::from_chrono(Utc::now() - chrono::TimeDelta::minutes(31));
        jobs(db)
            .update_one(
                store::local(&held),
                doc! {"$set":{"sent_at":old,"deadline":old}},
            )
            .await
            .unwrap();
        signal.send(()).unwrap();
        timeout(Duration::from_secs(10), run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stub.finishes.lock().unwrap()[0].1["failure"]["code"],
            "timeout"
        );
        assert_eq!(driver.starts.load(SeqCst), 0);
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
}

#[tokio::test]
async fn organization_delivery_renews_without_reset_until_the_submission_makes_progress() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = organization::fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &driver, &held, &session).await;
                response(db, &thread).await;
                complete(db, &thread).await;
                let old = DateTime::from_chrono(Utc::now() - chrono::Duration::hours(23));
                jobs(db)
                    .update_one(
                        store::local(&row),
                        doc! {"$set":{"sent_at":old,"deadline":old,"delivery_wait_at":old}},
                    )
                    .await
                    .unwrap();
                stub.finish_unavailable.store(true, SeqCst);
                remote::settle(&state, db, &store::owned(db, &row).await.unwrap(), None)
                    .await
                    .unwrap();
                let service = async |on: bool| {
                    db.collection::<Document>("downstream_services")
                        .update_one(
                            doc! {"slug":crate::services::assistant_direct::DIRECT_LLM_SLUG},
                            doc! {"$set":{"is_active":on}},
                        )
                        .await
                        .unwrap();
                };
                let retry = async || {
                    jobs(db)
                        .update_one(
                            doc! {"_id":&row.id},
                            doc! {"$set":{"due_at":DateTime::from_millis(0)}},
                        )
                        .await
                        .unwrap();
                    let next = acquire(&state).await;
                    assert_eq!(next.phase, "finishing");
                    assert_eq!(next.delivery_wait_at, Some(old));
                    remote::finish(&state, db, &next).await.unwrap();
                };
                let before = stub.beats.load(SeqCst);
                service(false).await;
                retry().await;
                service(true).await;
                stub.finish_unavailable.store(true, SeqCst);
                retry().await;
                service(false).await;
                retry().await;
                assert!(stub.beats.load(SeqCst) >= before + 2);
                service(true).await;
                stub.open_children.store(true, SeqCst);
                retry().await;
                let current = acquire(&state).await;
                assert_eq!(current.finish_attempt, 1);
                assert!(current.delivery_wait_at.is_none());
                {
                    let requests = stub.finishes.lock().unwrap();
                    assert_eq!(requests.len(), 3);
                    assert!(requests.iter().all(|r| r == &requests[0]));
                }
                let before = database_time(db).await;
                store::wait_to_deliver(db, &current).await.unwrap();
                let after = database_time(db).await;
                let next = jobs(db)
                    .find_one(doc! {"_id":&row.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert!((before..=after).contains(&next.delivery_wait_at.unwrap()));
                assert_eq!(driver.starts.load(SeqCst), 1);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

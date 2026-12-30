use super::*;
use crate::{
    handlers::{assistant_team as team, guild::Engine as ChatEngine},
    services::assistant_settings_service as settings,
};
use workspaces::{next_offer, offered};

pub(super) async fn limit(db: &Database, owner: &str, n: i32) {
    settings::update(
        db,
        owner,
        settings::Update {
            max_concurrent_subagent_turns: Some(n),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

pub(super) async fn offer(db: &Database, parent: &Run, item: &str, root: &str) {
    db.collection::<Document>(COLLECTION_NAME).insert_one(doc!{"_id":item,"user_id":&parent.user_id,"runtime_id":&parent.runtime_id,
        "workspace_id":&parent.workspace_id,"item":item,"event_id":item,"root":root,
        "agent_id":"part-agent","remote_id":format!("agt_{:026}",2),"sequence":2_i64,"generation":1_i64,
        "epoch":0_i64,"offer":1_i64,"active":false,"phase":"offered",
        "created_at":DateTime::now(),"due_at":DateTime::now()}).await.unwrap();
}

pub(super) async fn queue_part(db: &Database, parent: &Run, item: &str) {
    offer(db, parent, item, &parent.root).await;
    let part = store::acquire(db, &parent.runtime_id)
        .await
        .unwrap()
        .unwrap();
    assert!(store::reserve(db, &part).await.unwrap().is_none());
    assert!(
        store::acquire(db, &parent.runtime_id)
            .await
            .unwrap()
            .is_none()
    );
}

async fn lead(db: &Database) -> Run {
    let row = store::reserve(db, &next_offer(db).await)
        .await
        .unwrap()
        .unwrap();
    change(
        db,
        &row,
        doc! {"phase":"settled","has_children":true,"admitted_at":DateTime::now()},
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn workspace_ready_parent_queues_between_older_and_newer_work() {
    let db = offered(&["a", "a", "a"]).await;
    limit(&db, "owner", 1).await;
    let until = DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(5));
    let row = change(
        &db,
        &lead(&db).await,
        doc! {"remote_until":until,"deadline":until,"round":0},
    )
    .await
    .unwrap();
    jobs(&db)
        .update_one(doc! {"_id":"2"}, doc! {"$set":{"created_at":until}})
        .await
        .unwrap();
    assert!(!store::synthesis_turn(&db, &row).await.unwrap());
    let older = store::reserve(&db, &next_offer(&db).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(older.id, "1");
    let parent = store::owned(&db, &row).await.unwrap();
    assert!(!store::synthesis_turn(&db, &parent).await.unwrap());
    store::end(&db, &older, "submitted").await.unwrap();
    let newer = next_offer(&db).await;
    assert_eq!(newer.id, "2");
    assert!(store::reserve(&db, &newer).await.unwrap().is_none());
    assert!(store::synthesis_turn(&db, &parent).await.unwrap());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_two_waiting_leads_leave_both_places_to_their_parts() {
    for org in [false, true] {
        let db = offered(&["a", "b", "a", "b"]).await;
        limit(&db, "owner", 2).await;
        if org {
            jobs(&db)
                .update_many(doc! {}, doc! {"$set":{"owner_kind":"organization"}})
                .await
                .unwrap();
        }
        for (child, root) in [("2", "0"), ("3", "1")] {
            jobs(&db)
                .update_one(doc! {"_id":child}, doc! {"$set":{"root":root}})
                .await
                .unwrap();
        }
        let leads = [lead(&db).await, lead(&db).await];
        let mut parts = Vec::new();
        for parent in &leads {
            let part = store::reserve(&db, &next_offer(&db).await)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(part.root, parent.item);
            parts.push(part);
        }
        assert_eq!(
            jobs(&db)
                .count_documents(doc! {"active":true})
                .await
                .unwrap(),
            4
        );
        for part in parts {
            store::end(&db, &part, "submitted").await.unwrap();
        }
        for parent in leads {
            store::end(&db, &parent, "submitted").await.unwrap();
        }
        assert_eq!(
            jobs(&db)
                .count_documents(doc! {"phase":"ended","reason":"submitted"})
                .await
                .unwrap(),
            4
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn workspace_synthesis_waits_its_turn_when_new_work_fills_the_team_pool() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, _, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                limit(db, &owner, 1).await;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                jobs(db)
                    .update_one(store::local(&row), doc! {"$set":{"has_children":true}})
                    .await
                    .unwrap();
                modes::finish_model(db, &thread, "Draft").await;
                let lead = store::owned(db, &row).await.unwrap();
                let regular = ChatEngine::work_pool(&state, &row).await;
                let occupied = team::acquire(&state, regular).await.unwrap().unwrap();
                assert!(team::acquire(&state, regular).await.unwrap().is_none());
                let synthesis = ChatEngine::work_pool(&state, &lead).await;
                assert!(team::acquire(&state, synthesis).await.unwrap().is_none());
                // Drop schedules asynchronous cleanup. Release this exact
                // grant first so the next acquisition observes the free slot.
                assert!(
                    crate::services::coordination_service::SlotStore::release(
                        db,
                        occupied.token().unwrap()
                    )
                    .await
                    .unwrap()
                );
                drop(occupied);
                let _returning = team::acquire(&state, synthesis).await.unwrap().unwrap();
                assert!(team::acquire(&state, synthesis).await.unwrap().is_none());
                assert!(team::acquire(&state, regular).await.unwrap().is_none());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_waiting_agent_and_item_stay_busy_but_another_agent_can_work() {
    let db = offered(&["a", "b", "a", "b"]).await;
    limit(&db, "owner", 1).await;
    let parent = lead(&db).await;
    jobs(&db)
        .update_one(
            doc! {"_id":"1"},
            doc! {"$set":{"agent_id":&parent.agent_id}},
        )
        .await
        .unwrap();
    jobs(&db)
        .update_one(doc! {"_id":"2"}, doc! {"$set":{"item":&parent.item}})
        .await
        .unwrap();
    for _ in 0..2 {
        let blocked = next_offer(&db).await;
        assert!(store::reserve(&db, &blocked).await.unwrap().is_none());
    }
    let next = next_offer(&db).await;
    assert_eq!(next.id, "3");
    let started = store::reserve(&db, &next).await.unwrap().unwrap();
    store::end(&db, &started, "submitted").await.unwrap();
    assert!(store::acquire(&db, "runtime").await.unwrap().is_none());
    store::end(&db, &parent, "submitted").await.unwrap();
    assert!(
        store::reserve(&db, &next_offer(&db).await)
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_raising_the_setting_wakes_work_in_backoff() {
    let db = offered(&["a", "b"]).await;
    limit(&db, "owner", 1).await;
    store::reserve(&db, &next_offer(&db).await)
        .await
        .unwrap()
        .unwrap();
    let waiting = next_offer(&db).await;
    assert!(store::reserve(&db, &waiting).await.unwrap().is_none());
    limit(&db, "owner", 2).await;
    assert_eq!(next_offer(&db).await.id, waiting.id);
    db.drop().await.unwrap();
}

async fn same_agent(kind: &str, coordinates: Vec<&str>, places: i32) -> Database {
    let db = offered(&["a"; 4]).await;
    limit(&db, "owner", places).await;
    db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .insert_one(
            doc! {"_id":"lead","user_id":"owner","kind":kind,"coordinator_workspaces":coordinates},
        )
        .await
        .unwrap();
    jobs(&db)
        .update_many(
            doc! {},
            doc! {"$set":{"agent_id":"lead","remote_id":"remote"}},
        )
        .await
        .unwrap();
    db
}

#[tokio::test]
async fn workspace_parallel_goals_share_owner_places_only_for_coordinators_and_nyxbot() {
    registration::TEST_READY
        .scope((), async {
            for (kind, coordinates, places, expected) in [
                ("specialist", vec!["a"], 3, 3),
                ("specialist", vec![], 3, 1),
                ("specialist", vec!["a"], 1, 1),
                ("nyxbot", vec![], 3, 3),
            ] {
                let leads = kind == "nyxbot" || !coordinates.is_empty();
                let db = same_agent(kind, coordinates, places).await;
                let mut running = vec![];
                for n in 0..4 {
                    let offer = next_offer(&db).await;
                    assert_eq!(offer.id, n.to_string());
                    if n < expected {
                        assert!(!store::keeps_waiting(&db, &offer).await.unwrap());
                        let row = store::reserve(&db, &offer).await.unwrap().unwrap();
                        assert_eq!(row.parked, leads.then(|| format!("turn:{}", row.id)));
                        running.push(row);
                    } else {
                        assert!(store::reserve(&db, &offer).await.unwrap().is_none());
                    }
                }
                assert!(store::acquire(&db, "runtime").await.unwrap().is_none());
                store::end(&db, &running[0], "submitted").await.unwrap();
                let retry = next_offer(&db).await;
                assert_eq!(retry.id, expected.to_string());
                assert!(store::reserve(&db, &retry).await.unwrap().is_some());
                db.drop().await.unwrap();
            }
        })
        .await;
}

#[tokio::test]
async fn workspace_former_coordinator_takes_no_turn_beside_its_running_goals() {
    registration::TEST_READY
        .scope((), async {
            let db = same_agent("specialist", vec!["a"], 3).await;
            let first = store::reserve(&db, &next_offer(&db).await)
                .await
                .unwrap()
                .unwrap();
            db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":"lead"},
                    doc! {"$set":{"coordinator_workspaces":[]}},
                )
                .await
                .unwrap();
            let next = next_offer(&db).await;
            assert!(store::reserve(&db, &next).await.unwrap().is_none());
            store::end(&db, &first, "submitted").await.unwrap();
            let row = store::reserve(&db, &next_offer(&db).await)
                .await
                .unwrap()
                .unwrap();
            assert!(row.parked.is_none());
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn workspace_coordinator_needs_open_goals_and_cannot_claim_the_same_item_twice() {
    let db = same_agent("specialist", vec!["a"], 3).await;
    let first = store::reserve(&db, &next_offer(&db).await)
        .await
        .unwrap()
        .unwrap();
    let next = next_offer(&db).await;
    assert!(store::reserve(&db, &next).await.unwrap().is_none());
    registration::TEST_READY
        .scope((), async {
            jobs(&db)
                .update_one(
                    doc! {"_id":"2"},
                    doc! {"$set":{"item":&first.item,"offer":2_i64}},
                )
                .await
                .unwrap();
            let duplicate = next_offer(&db).await;
            assert_eq!(duplicate.item, first.item);
            assert!(store::reserve(&db, &duplicate).await.unwrap().is_none());
            assert_eq!(
                jobs(&db)
                    .count_documents(doc! {"active":true,"item":&first.item})
                    .await
                    .unwrap(),
                1
            );
        })
        .await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_twenty_open_goals_block_the_next_offer_until_one_ends() {
    registration::TEST_READY
        .scope((), async {
            let db = offered(&["a"; 21]).await;
            jobs(&db)
                .update_many(doc! {}, doc! {"$set":{"agent_id":"lead"}})
                .await
                .unwrap();
            let mut leads = Vec::new();
            for _ in 0..20 {
                let row = lead(&db).await;
                change(&db, &row, doc! {"parked":&row.id}).await.unwrap();
                leads.push(row);
            }
            let extra = next_offer(&db).await;
            assert!(store::reserve(&db, &extra).await.unwrap().is_none());
            assert_eq!(
                jobs(&db)
                    .count_documents(doc! {"active":true})
                    .await
                    .unwrap(),
                20
            );
            store::end(&db, &leads[0], "submitted").await.unwrap();
            let retry = next_offer(&db).await;
            assert_eq!(retry.id, extra.id);
            assert!(store::reserve(&db, &retry).await.unwrap().is_some());
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn workspace_agent_index_allows_only_one_unparked_turn() {
    use mongodb::error::{ErrorKind, WriteFailure};

    let db = offered(&["a", "b"]).await;
    let runs = jobs(&db);
    let turn = doc! {"$set":{"agent_id":"lead","active":true}};
    runs.update_one(doc! {"_id":"0"}, turn.clone())
        .await
        .unwrap();
    let error = runs
        .update_one(doc! {"_id":"1"}, turn.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(error.kind.as_ref(), ErrorKind::Write(WriteFailure::WriteError(e)) if e.code == 11000)
    );
    runs.update_one(doc! {"_id":"0"}, doc! {"$set":{"parked":"0"}})
        .await
        .unwrap();
    runs.update_one(doc! {"_id":"1"}, turn).await.unwrap();
    assert_eq!(runs.count_documents(doc! {"active":true}).await.unwrap(), 2);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_open_goals_repair_both_generations_before_retiring_the_index() {
    use mongodb::{IndexModel, options::IndexOptions};

    let db = offered(&["a", "a", "a", "b", "b"]).await;
    let runs = jobs(&db);
    runs.create_index(
        IndexModel::builder()
            .keys(doc! {"agent_id":1})
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! {"active":true})
                    .build(),
            )
            .build(),
    )
    .await
    .unwrap();
    let waiting = lead(&db).await;
    runs.update_one(
        doc! {"_id":"1"},
        doc! {"$set":{"active":true,"phase":"running","parked":"1"},"$unset":{"due_at":1}},
    )
    .await
    .unwrap();
    runs.update_one(
        doc! {"_id":"4"},
        doc! {"$set":{"user_id":"other","active":true,"phase":"running","parked":"turn:4"},"$unset":{"due_at":1}},
    )
    .await
    .unwrap();
    runs.update_many(
        doc! {"phase":"offered","active":false},
        doc! {"$set":{"agent_id":&waiting.agent_id}},
    )
    .await
    .unwrap();

    let extra = next_offer(&db).await;
    assert!(store::reserve(&db, &extra).await.unwrap().is_none());
    assert!(
        runs.list_index_names()
            .await
            .unwrap()
            .iter()
            .any(|s| s == "agent_id_1")
    );
    assert!(store::owned(&db, &waiting).await.unwrap().parked.is_none());

    registration::TEST_READY
        .scope((), async {
            let next = next_offer(&db).await;
            let running = store::reserve(&db, &next).await.unwrap().unwrap();
            assert!(
                !runs
                    .list_index_names()
                    .await
                    .unwrap()
                    .iter()
                    .any(|s| s == "agent_id_1")
            );
            assert_eq!(
                store::owned(&db, &waiting).await.unwrap().parked.as_ref(),
                Some(&waiting.id)
            );
            assert!(
                runs.find_one(doc! {"_id":"1","parked":{"$exists":false}})
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(
                runs.find_one(doc! {"_id":"4","parked":"turn:4"})
                    .await
                    .unwrap()
                    .is_some()
            );
            change(&db, &waiting, doc! {"phase":"finishing"})
                .await
                .unwrap();
            runs.update_one(
                doc! {"_id":&extra.id},
                doc! {"$currentDate":{"due_at":true}},
            )
            .await
            .unwrap();
            assert!(
                store::reserve(&db, &next_offer(&db).await)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                store::owned(&db, &waiting).await.unwrap().parked.as_ref(),
                Some(&waiting.id)
            );
            assert!(store::owned(&db, &running).await.unwrap().parked.is_none());
        })
        .await;
    db.drop().await.unwrap();
}

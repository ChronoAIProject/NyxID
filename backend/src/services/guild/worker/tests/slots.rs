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

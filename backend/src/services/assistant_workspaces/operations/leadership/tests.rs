use super::*;
use crate::{
    services::{assistant_workspaces::tests::WS, guild},
    test_utils::{connect_transaction_test_database_with_command_handler, test_app_state},
};
use mongodb::event::{EventHandler, command::CommandEvent};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn workspace_leadership_reads_personal_flags_once_for_a_full_agent_page() {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let db = connect_transaction_test_database_with_command_handler(
        "workspace_flags",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && matches!(e.command.get_str("find"), Ok("feature_flag_overrides"))
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }),
    )
    .await;
    let mut state = test_app_state(db.clone());
    let cfg = Arc::new(guild::configured());
    state.guild = Some(cfg.clone());
    let person = Person {
        user: Uuid::new_v4(),
        sid: Uuid::new_v4(),
    };
    let member = "mem_00000000000000000000000000";
    let mut items = vec![];
    let now = mongodb::bson::DateTime::now();
    let rows=(0..PAGE_SIZE).map(|i| {
        let agent=format!("local-{i}");
        let remote=format!("agt_{i:026}");
        items.push(json!({"id":remote,"runtime_id":cfg.runtime_id,"revision":1,"external_id":agent,
            "owner":{"type":"member","id":member},"state":"active","enabled":true,"access":"owner","name":"Editor"}));
        doc!{"_id":&agent,"agent_id":&agent,"remote_id":remote,"user_id":person.user.to_string(),"member_id":member,
            "workspace_id":WS,"runtime_id":&cfg.runtime_id,"generation":1_i64,"observed_generation":1_i64,
            "desired":true,"status":"active","may_be_live":true,"created_at":now,"updated_at":now}
    }).collect::<Vec<_>>();
    db.collection::<mongodb::bson::Document>(guild_share::COLLECTION_NAME)
        .insert_many(rows)
        .await
        .unwrap();
    let bytes = serde_json::to_vec(&json!({"items":items})).unwrap();
    let ws = WS.to_string().try_into().unwrap();
    reads.store(0, Ordering::Relaxed);
    for n in 1..=2 {
        let out = agents(&state, person, &ws, &bytes).await.unwrap();
        assert_eq!(out["items"].as_array().unwrap().len(), PAGE_SIZE);
        assert_eq!(reads.load(Ordering::Relaxed), n);
    }
    for (status, hint) in [
        ("pending", "saving"),
        ("retrying", "saving"),
        ("blocked", "unavailable"),
    ] {
        db.collection::<mongodb::bson::Document>(guild_share::COLLECTION_NAME)
            .update_one(
                doc! {"agent_id":"local-0"},
                doc! {"$set":{"generation":2_i64,"status":status,"tools":"read_and_create"}},
            )
            .await
            .unwrap();
        let out = agents(&state, person, &ws, &bytes).await.unwrap();
        assert_eq!(out["items"][0]["leadership"]["status"], hint);
    }
    db.drop().await.unwrap();
}

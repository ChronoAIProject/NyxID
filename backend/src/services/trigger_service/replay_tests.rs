use super::*;
use crate::test_utils::{connect_transaction_test_database, test_encryption_keys};

#[tokio::test]
async fn replay_refuses_a_label_revision_changed_before_claim() {
    let db = connect_transaction_test_database("trigger_replay_revision").await;
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move || {
            let sent = sent.clone();
            async move {
                sent.send(()).unwrap();
                axum::http::StatusCode::NO_CONTENT
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _origin =
        crate::services::resource_adapter::register_test_origin(&format!("http://{address}"));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let keys = test_encryption_keys();
    let fixture = tests::webhook_trigger(&keys, format!("http://{address}/hook")).await;
    db.collection(crate::models::user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(
            &fixture.user_id,
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    db.collection::<Trigger>(TRIGGERS)
        .insert_one(&fixture)
        .await
        .unwrap();
    let trigger = get_for_actor(&db, &fixture.user_id, &fixture.id)
        .await
        .unwrap();
    admit_webhook_delivery(
        &db,
        &keys,
        &trigger,
        "revision-event",
        serde_json::json!({"fixture":true}),
        72,
        1024 * 1024,
    )
    .await
    .unwrap();
    db.collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES)
        .update_one(
            doc! {"trigger_id": &trigger.id},
            doc! {"$set":{"status":"failed"}},
        )
        .await
        .unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let replay = REPLAY_CONFIGURATION_READ.scope(
        (entered.clone(), release.clone()),
        redeliver(
            &db,
            &keys,
            &trigger,
            "revision-event",
            1024 * 1024,
            Some(ReplayExpectation {
                actor_id: &trigger.user_id,
                revision: trigger.updated_at.timestamp_millis(),
                attempts: 0,
            }),
        ),
    );
    let change_label = async {
        entered.notified().await;
        update(
            &db,
            &keys,
            &trigger,
            UpdateInput {
                label: Some("Updated fixture label".into()),
                status: None,
                schedule: None,
                overlap: None,
                delivery: None,
            },
        )
        .await
        .unwrap();
        release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(replay, change_label)
    })
    .await
    .expect("bounded replay admission interleaving");
    server.abort();
    assert!(
        matches!(result, Err(AppError::Conflict(_))),
        "changed configuration must refuse replay before dispatch; accepted={}",
        result.is_ok()
    );
    assert!(
        received.try_recv().is_err(),
        "the receiver must see no replay"
    );
}

#[tokio::test]
async fn replay_stale_attempt_rolls_back_admission_fence() {
    let db = connect_transaction_test_database("trigger_replay_rollback").await;
    let keys = test_encryption_keys();
    let fixture = tests::webhook_trigger(&keys, "https://receiver.example.test/hook".into()).await;
    db.collection::<Trigger>(TRIGGERS)
        .insert_one(&fixture)
        .await
        .unwrap();
    let trigger = get_for_actor(&db, &fixture.user_id, &fixture.id)
        .await
        .unwrap();
    admit_webhook_delivery(
        &db,
        &keys,
        &trigger,
        "stale-attempt",
        serde_json::json!({"fixture":true}),
        72,
        1024 * 1024,
    )
    .await
    .unwrap();
    db.collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES)
        .update_one(
            doc! {"trigger_id": &trigger.id},
            doc! {"$set":{"status":"failed","attempts":1_i32}},
        )
        .await
        .unwrap();
    let result = redeliver(
        &db,
        &keys,
        &trigger,
        "stale-attempt",
        1024 * 1024,
        Some(ReplayExpectation {
            actor_id: &trigger.user_id,
            revision: trigger.updated_at.timestamp_millis(),
            attempts: 0,
        }),
    )
    .await;
    assert!(matches!(result, Err(AppError::Conflict(_))));
    let current = get_for_actor(&db, &trigger.user_id, &trigger.id)
        .await
        .unwrap();
    assert_eq!(current.updated_at, trigger.updated_at);
    let admission = db
        .collection::<bson::Document>(TRIGGERS)
        .find_one(doc! {"_id": &trigger.id})
        .await
        .unwrap()
        .unwrap();
    assert!(!admission.contains_key("run_version"));
    let record = db
        .collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES)
        .find_one(doc! {"trigger_id": &trigger.id, "event_id":"stale-attempt"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.status, TriggerDeliveryRecordStatus::Failed);
    assert_eq!(record.attempts, 1);
}

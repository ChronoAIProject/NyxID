use super::*;

#[tokio::test]
async fn cursor_replica_blocks_v2() {
    let f = fixture("sandbox_mixed_cursor_replica").await;
    let (producer, billing) = raw_billing(&f).await;
    let (event, _, _) = custody_with_policy(&f, &producer).await;
    let event_id = event["event_id"].as_str().unwrap();
    activate_test_fleet(&f.db).await;
    let replicas = f.db.collection::<Document>(REPLICAS);
    let mut old = replicas
        .find_one(doc! {"_id":"test-process"})
        .await
        .unwrap()
        .unwrap();
    old.insert("_id", "cursor-only");
    old.insert("generation_id", "cursor-only");
    old.insert("capabilities", vec!["billing:sandbox-raw-finance-v1"]);
    let initial = wallet_document(&f).await;
    replicas.insert_one(&old).await.unwrap();
    assert_held(&f, &billing, event_id, &initial, "cursor-only replica").await;
    replicas
        .delete_one(doc! {"_id":"cursor-only"})
        .await
        .unwrap();

    let rollout = f.db.collection::<Document>("security_rollouts");
    let activation = rollout
        .find_one_and_delete(doc! {"capability":fleet::CAPABILITY})
        .await
        .unwrap()
        .unwrap();
    assert!(report(&f.db, fleet::CAPABILITY).await.unwrap().ready);
    assert_held(&f, &billing, event_id, &initial, "v2 activation missing").await;
    rollout.insert_one(activation).await.unwrap();
    make_fact_due(&f, event_id).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let floor = application_floor(&f.db).await.unwrap();
    assert_eq!(
        floor.get_str("_id").unwrap(),
        "sandbox_raw_financial_protocol_v1"
    );
    assert_eq!(
        f.db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        3
    );

    replicas.insert_one(old).await.unwrap();
    age_deliveries(&f).await;
    let exposure = wallet_document(&f).await;
    assert_eq!(
        billing
            .reconciler()
            .push_usage_for_test()
            .await
            .unwrap()
            .pushed,
        0
    );
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 0);
    let snapshot = wallet(&f).await;
    assert!(
        webhook::refresh_wallet_balance(&f.db, &snapshot, Credits::from_whole(10))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(wallet_document(&f).await, exposure);
    assert_eq!(application_floor(&f.db).await.unwrap(), floor);

    replicas
        .delete_one(doc! {"_id":"cursor-only"})
        .await
        .unwrap();
    assert!(
        billing
            .reconciler()
            .push_usage_for_test()
            .await
            .unwrap()
            .pushed
            > 0
    );
    assert!(
        webhook::refresh_wallet_balance(&f.db, &wallet(&f).await, Credits::from_whole(10))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    f.db.drop().await.unwrap();
}

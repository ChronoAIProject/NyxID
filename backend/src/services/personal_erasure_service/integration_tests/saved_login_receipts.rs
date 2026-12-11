use super::*;
use crate::models::saved_login_create_receipt::COLLECTION_NAME as RECEIPTS;

#[tokio::test]
async fn prior_revision_reconciles_receipts_by_owner_and_actor() {
    let (db, person) = tests::fixture().await;
    let state = test_app_state(db.clone());
    let accepted = accept(&db, &person, &person, None).await.unwrap();
    db.collection::<Document>(USERS)
        .delete_one(doc! {"_id": &person})
        .await
        .unwrap();
    let jobs = db.collection::<Document>(JOBS);
    jobs.update_one(
        doc! {"_id": &accepted.id},
        vec![doc! {"$set": {
            "status": "complete",
            "completed_at": "$$NOW",
            "local_inventory_revision": 11,
            "retry_at": "$$NOW",
        }}],
    )
    .await
    .unwrap();

    let other = uuid::Uuid::new_v4().to_string();
    let receipts = db.collection::<Document>(RECEIPTS);
    receipts
        .insert_many([
            doc! {"_id":"owner", "user_id":&person, "actor_user_id":&other},
            doc! {"_id":"actor", "user_id":&other, "actor_user_id":&person},
            doc! {"_id":"bystander", "user_id":&other, "actor_user_id":&other},
        ])
        .await
        .unwrap();

    assert!(worker::reconcile_completed_once(&state).await.unwrap());
    assert_eq!(receipts.count_documents(doc! {}).await.unwrap(), 1);
    assert!(
        receipts
            .find_one(doc! {"_id":"bystander"})
            .await
            .unwrap()
            .is_some()
    );
    let job = jobs
        .find_one(doc! {"_id": &accepted.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        job.get_i32("local_inventory_revision"),
        Ok(local::EFFECTIVE_LOCAL_INVENTORY_REVISION as i32)
    );
    assert!(!worker::reconcile_completed_once(&state).await.unwrap());
    db.drop().await.unwrap();
}

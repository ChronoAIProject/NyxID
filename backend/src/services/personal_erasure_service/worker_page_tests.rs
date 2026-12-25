use super::*;
use crate::services::{
    job_health::mongo::page_tests::{add, budget, database, id},
    personal_erasure_orphan_sweep::jobs as orphans,
};

#[tokio::test]
async fn erasure_workers_check_quiet_queues_before_claiming() {
    let db = database("quiet_erasure").await;
    super::super::ensure_erasure_indexes_without_owner_gaps(&db)
        .await
        .unwrap();
    let state = crate::test_utils::test_app_state(db.clone());
    let now = bson::DateTime::now();
    let mut schedule = CompletedReconciliationSchedule::default();
    schedule.scanned(std::time::Instant::now(), false);
    for (from, to) in [(0, 0), (0, 1), (1, 100), (100, 300)] {
        add(&db,JOBS,(from..to).map(|i|doc! {"_id":id(i),"user_id":id(i),"status":"complete","inventory_version":INVENTORY_VERSION,"local_inventory_revision":super::super::local::EFFECTIVE_LOCAL_INVENTORY_REVISION})).await;
        add(
            &db,
            preparation::PREPARATIONS,
            (from..to).map(|i| doc! {"_id":id(i),"status":"ready"}),
        )
        .await;
        add(
            &db,
            provider::EFFECTS,
            (from..to).map(|i| doc! {"_id":id(i),"kind":"oauth_issuance","status":"complete"}),
        )
        .await;
        add(
            &db,
            orphans::JOBS,
            (from..to).map(|i| doc! {"_id":id(i),"status":"complete","updated_at":now}),
        )
        .await;
        eprintln!("personal {to}");
        budget(DbJob::PersonalErasure, tick(&state, &mut schedule), 1).await;
        eprintln!("orphan {to}");
        assert!(
            !budget(DbJob::PersonalErasure, orphans::run_once(&db), 1)
                .await
                .unwrap()
        );
    }

    let effects = db.collection::<Document>(provider::EFFECTS);
    for (n, status) in ["in_flight", "received"].into_iter().enumerate() {
        let key = id(301 + n);
        effects.insert_one(doc! {"_id":&key,"user_id":&key,"kind":"oauth_issuance","status":status,"updated_at":now}).await.unwrap();
        assert_eq!(pending_work(&db).await.unwrap(), Work::Quiet);
        effects
            .update_one(
                doc! {"_id":&key},
                doc! {"$set":{"updated_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        tick(&state, &mut schedule).await;
        assert!(
            effects
                .find_one(doc! {"_id":&key,"status":"operator_action"})
                .await
                .unwrap()
                .is_some()
        );
    }
    // A provider retry is independent of a personal job. Missing material
    // is disposed of locally by the live worker, without provider calls.
    let key = id(303);
    effects
        .insert_one(
            doc! {"_id":&key,"user_id":&key,"status":"pending","retry_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::hours(1))},
        )
        .await
        .unwrap();
    tick(&state, &mut schedule).await;
    assert!(
        effects
            .find_one(doc! {"_id":&key,"attempts":null})
            .await
            .unwrap()
            .is_some()
    );
    effects
        .update_one(doc! {"_id":&key}, doc! {"$unset":{"retry_at":""}})
        .await
        .unwrap();
    tick(&state, &mut schedule).await;
    assert!(
        effects
            .find_one(doc! {"_id":&key,"status":"operator_action","attempts":1})
            .await
            .unwrap()
            .is_some()
    );

    let user = id(304);
    db.collection::<Document>(USERS)
        .insert_one(doc! {"_id":&user,"user_type":"person"})
        .await
        .unwrap();
    db.collection::<Document>(crate::models::user_api_key::COLLECTION_NAME)
        .insert_one(doc! {"_id":&user,"user_id":&user,"access_token_encrypted":true})
        .await
        .unwrap();
    assert!(!preparation::ready_or_enqueue(&db, &user).await.unwrap());
    tick(&state, &mut schedule).await;
    assert!(
        db.collection::<Document>(preparation::PREPARATIONS)
            .find_one(doc! {"_id":&user,"phase":"scan"})
            .await
            .unwrap()
            .is_some()
    );

    let sweep = orphans::start(&db, &user, false, None).await.unwrap();
    assert!(orphans::run_once(&db).await.unwrap());
    assert!(
        db.collection::<Document>(orphans::JOBS)
            .find_one(doc! {"_id":sweep.job_id,"scan_spec":{"$gt":0}})
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn accepted_erasure_and_vendor_invalidations_run_on_the_next_tick() {
    let (db, user) = super::super::tests::fixture().await;
    let state = crate::test_utils::test_app_state(db.clone());
    let mut schedule = CompletedReconciliationSchedule::default();
    tick(&state, &mut schedule).await;
    assert!(!schedule.due(std::time::Instant::now()));
    let mut job = accept(&db, &user, &user, None).await.unwrap();
    tick(&state, &mut schedule).await;
    assert!(
        db.collection::<Document>(JOBS)
            .find_one(doc! {"_id":&job.id,"status":"pending","domains.0.status":"complete"})
            .await
            .unwrap()
            .is_some()
    );

    // The retained vendor checkpoint still requires current evidence.
    job.status = ErasureStatus::Complete;
    job.local_inventory_revision = super::super::local::EFFECTIVE_LOCAL_INVENTORY_REVISION;
    for d in &mut job.domains {
        d.status = DomainStatus::Complete;
    }
    db.collection::<PersonalErasureJob>(JOBS)
        .replace_one(doc! {"_id":&job.id}, &job)
        .await
        .unwrap();
    assert_eq!(pending_work(&db).await.unwrap(), Work::EvidenceOnly);
    tick(&state, &mut schedule).await;
    assert!(db.collection::<Document>(JOBS).find_one(doc!{"_id":&job.id,"status":"pending","domains":{"$elemMatch":{"domain":"vendor","status":"pending"}}}).await.unwrap().is_some());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn erasure_selection_error_still_checks_independent_queues() {
    let db = database("erasure_selection_error").await;
    let state = crate::test_utils::test_app_state(db.clone());
    // An unreadable job view makes the page query fail. Preparation
    // still precedes the job read in the individual path.
    let user = id(0);
    db.collection::<Document>(USERS)
        .insert_one(doc! {"_id":&user})
        .await
        .unwrap();
    db.collection::<Document>(crate::models::user_api_key::COLLECTION_NAME)
        .insert_one(doc! {"user_id":&user,"access_token_encrypted":true})
        .await
        .unwrap();
    assert!(!preparation::ready_or_enqueue(&db, &user).await.unwrap());
    db.collection::<Document>(JOBS).drop().await.unwrap();
    db.run_command(
        doc! {"create":JOBS,"viewOn":USERS,"pipeline":[{"$set":{"status":{"$divide":[1,0]}}}]},
    )
    .await
    .unwrap();
    assert!(pending_work(&db).await.is_err());
    tick(&state, &mut CompletedReconciliationSchedule::default()).await;
    assert!(
        db.collection::<Document>(preparation::PREPARATIONS)
            .find_one(doc! {"_id":&user,"phase":"scan"})
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}

use super::*;

fn disable_before_fence(f: &Fixture) {
    let users = f.state.db.collection::<Document>(USERS);
    let actor = f.owner.clone();
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command: "update",
        collection: crate::services::erasure_admission::COLLECTION,
        action: Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    users
                        .update_one(doc! {"_id":actor}, doc! {"$set":{"is_active":false}})
                        .await
                        .unwrap();
                });
            });
        }),
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_login_receipt_serializes_against_acting_person_disable() {
    let f = Fixture::new("saved_login_receipt_disable").await;
    enable(&f).await;
    disable_before_fence(&f);
    let (status, _) = REQUEST
        .scope((), create(&f, &fresh_id(), &login("disabled actor")))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert_eq!(created_intent_count(&f).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_login_receipt_rechecks_authority_after_recovery_reads() {
    for variant in ["recovered", "conflicting", "deleted"] {
        let f = Fixture::new("saved_login_recovery_authority").await;
        enable(&f).await;
        let id = fresh_id();
        let payload = login("original");
        let (status, original) = create(&f, &id, &payload).await;
        assert_eq!(status, StatusCode::CREATED);
        if variant == "deleted" {
            let path = format!("/api/v1/saved-logins/{}", original["id"].as_str().unwrap());
            assert_eq!(
                call(&f, &path, &f.owner, "DELETE", &Value::Null).await.0,
                StatusCode::NO_CONTENT
            );
        }
        let (collection, retry) = if variant == "conflicting" {
            (RECEIPTS, login("changed"))
        } else {
            (SAVED_LOGINS, payload)
        };
        let users = f.state.db.collection::<Document>(USERS);
        let actor = f.owner.clone();
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "find",
            collection,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        users
                            .update_one(doc! {"_id":actor}, doc! {"$set":{"is_active":false}})
                            .await
                            .unwrap();
                    });
                });
            }),
        });
        let result = REQUEST.scope((), create(&f, &id, &retry)).await;
        assert_eq!(result.0, StatusCode::FORBIDDEN, "{variant}");
        assert!(result.1.get("id").is_none());
        assert!(f.monitor.lock().unwrap().before_write.is_none());
        assert_eq!(created_intent_count(&f).await, 1);
        assert_eq!(f.rows(RECEIPTS).await.len(), 1);
    }
}

async fn org_for(f: &Fixture) -> String {
    use crate::models::org_membership::{
        COLLECTION_NAME, MemberScopeSource, OrgMembership, OrgRole,
    };
    let id = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&id, UserType::Org))
        .await
        .unwrap();
    f.state
        .db
        .collection::<OrgMembership>(COLLECTION_NAME)
        .insert_one(OrgMembership {
            eligibility_revision: 0,
            id: Uuid::new_v4().to_string(),
            org_user_id: id.clone(),
            member_user_id: f.owner.clone(),
            role: OrgRole::Admin,
            scope_source: MemberScopeSource::Override,
            allowed_service_ids: None,
            created_at: Utc::now(),
            revoked_at: None,
        })
        .await
        .unwrap();
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_login_receipt_serializes_against_org_admin_revocation() {
    let f = Fixture::new("saved_login_receipt_org_race").await;
    enable(&f).await;
    let org = org_for(&f).await;
    let request = json!({"request_id":fresh_id(),"login":login("org race")});
    let path = format!("{ROUTE}?owner_id={org}");
    add_other_admin(&f, &org).await;
    let db = f.state.db.clone();
    let org_key = org.clone();
    let actor = f.owner.clone();
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command: "update",
        collection: crate::services::erasure_admission::COLLECTION,
        action: Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    tokio::spawn(async move {
                        crate::services::org_service::revoke_membership(&db, &org_key, &actor)
                            .await
                            .unwrap();
                    })
                    .await
                    .unwrap();
                });
            });
        }),
    });
    assert_eq!(
        REQUEST
            .scope((), call(&f, &path, &f.owner, "POST", &request))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert_eq!(created_intent_count(&f).await, 0);
}

#[tokio::test]
async fn saved_login_receipt_org_deletion_purges_its_receipt() {
    let f = Fixture::new("saved_login_receipt_org_cleanup").await;
    enable(&f).await;
    let org = org_for(&f).await;
    let request = json!({"request_id":fresh_id(),"login":login("org cleanup")});
    let path = format!("{ROUTE}?owner_id={org}");
    assert_eq!(
        call(&f, &path, &f.owner, "POST", &request).await.0,
        StatusCode::CREATED
    );
    let actor = audit_service::AuditActor::from_auth_user(&f.auth());
    crate::services::org_service::delete_org_user(&f.state.db, &org, &actor)
        .await
        .unwrap();
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert_eq!(
        call(&f, &path, &f.owner, "POST", &request).await.0,
        StatusCode::FORBIDDEN
    );
}

async fn add_other_admin(f: &Fixture, org: &str) {
    use crate::models::org_membership::{COLLECTION_NAME, OrgMembership, OrgRole};
    let other = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    f.state
        .db
        .collection::<OrgMembership>(COLLECTION_NAME)
        .insert_one(crate::test_utils::test_membership(
            org,
            &other,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn saved_login_receipt_acting_person_erasure_keeps_org_login() {
    use crate::services::personal_erasure_service::{accept, process_one};
    let f = Fixture::new("saved_login_receipt_actor_erasure").await;
    enable(&f).await;
    let org = org_for(&f).await;
    add_other_admin(&f, &org).await;
    let path = format!("{ROUTE}?owner_id={org}");
    let request = json!({"request_id":fresh_id(),"login":login("org login")});
    assert_eq!(
        call(&f, &path, &f.owner, "POST", &request).await.0,
        StatusCode::CREATED
    );
    accept(&f.state.db, &f.owner, &f.owner, None).await.unwrap();
    for _ in 0..640 {
        if f.rows(RECEIPTS).await.is_empty() {
            assert_eq!(f.rows(SAVED_LOGINS).await.len(), 1);
            return;
        }
        f.state
            .db
            .collection::<Document>(crate::models::personal_erasure::COLLECTION_NAME)
            .update_many(doc! {}, vec![doc! {"$set":{"retry_at":"$$NOW"}}])
            .await
            .unwrap();
        process_one(&f.state).await.unwrap();
    }
    panic!("acting-person erasure did not purge the org-owned receipt");
}

#[tokio::test]
async fn saved_login_receipt_claim_paused_across_expiry_rolls_back() {
    use crate::services::saved_login_service::receipt_test_clock;
    use std::sync::atomic::{AtomicI64, Ordering};

    let f = Fixture::new("saved_login_receipt_deadline").await;
    enable(&f).await;
    let now = Utc::now().timestamp_millis();
    let id = request_id(now - 24 * 60 * 60 * 1000 + 25);
    let clock = Arc::new(AtomicI64::new(now));
    let middle = clock.clone();
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command: "insert",
        collection: RECEIPTS,
        action: Box::new(move || {
            middle.store(now + 25, Ordering::SeqCst);
        }),
    });
    let payload = login("deadline");
    let (status, _) = receipt_test_clock
        .scope(clock.clone(), REQUEST.scope((), create(&f, &id, &payload)))
        .await;
    assert_eq!(clock.load(Ordering::SeqCst), now + 25);
    assert_eq!(status, StatusCode::GONE);
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert_eq!(created_intent_count(&f).await, 0);
    assert_eq!(
        receipt_test_clock
            .scope(clock, create(&f, &id, &payload))
            .await
            .0,
        StatusCode::GONE
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_login_receipt_recovery_paused_across_expiry_and_purge_cannot_claim() {
    use crate::services::saved_login_service::receipt_test_clock;
    use std::sync::atomic::{AtomicI64, Ordering};

    let f = Fixture::new("saved_login_receipt_purge").await;
    enable(&f).await;
    let now = Utc::now().timestamp_millis();
    let id = request_id(now - 24 * 60 * 60 * 1000 + 25);
    let clock = Arc::new(AtomicI64::new(now));
    let payload = login("purge");
    let (status, created) = receipt_test_clock
        .scope(clock.clone(), create(&f, &id, &payload))
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let receipts = f.state.db.collection::<Document>(RECEIPTS);
    let key = id.clone();
    let during_lookup = clock.clone();
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command: "find",
        collection: SAVED_LOGINS,
        action: Box::new(move || {
            during_lookup.store(now + 25 + 120_000, Ordering::SeqCst);
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    let removed = receipts.delete_one(doc! {"request_id": key}).await.unwrap();
                    assert_eq!(removed.deleted_count, 1);
                });
            });
        }),
    });
    assert_eq!(
        receipt_test_clock
            .scope(clock.clone(), REQUEST.scope((), create(&f, &id, &payload)))
            .await
            .0,
        StatusCode::GONE
    );
    assert_eq!(
        receipt_test_clock
            .scope(clock, create(&f, &id, &payload))
            .await
            .0,
        StatusCode::GONE
    );
    assert!(f.rows(RECEIPTS).await.is_empty());
    let rows = f.rows(SAVED_LOGINS).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get_str("_id").unwrap(),
        created["id"].as_str().unwrap()
    );
    assert_eq!(created_intent_count(&f).await, 1);
}

#[tokio::test]
async fn saved_login_receipt_recovers_after_commit_acknowledgement_is_lost() {
    let f = Fixture::new("saved_login_receipt_commit_loss").await;
    enable(&f).await;
    let id = fresh_id();
    let payload = login("lost commit");
    f.monitor.lock().unwrap().stop_after_commit = true;
    let lost = AssertUnwindSafe(REQUEST.scope((), create(&f, &id, &payload)))
        .catch_unwind()
        .await;
    assert!(
        lost.is_err_and(|panic| panic.is::<ProcessStopped>()),
        "fixture must drop the response after durable COMMIT"
    );
    let (status, recovered) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::OK);
    let receipts = f.rows(RECEIPTS).await;
    assert_eq!(receipts.len(), 1);
    assert_eq!(
        receipts[0].get_str("login_id").unwrap(),
        recovered["id"].as_str().unwrap()
    );
    assert_eq!(f.rows(SAVED_LOGINS).await.len(), 1);
    assert_eq!(created_intent_count(&f).await, 1);
}

#[tokio::test]
async fn saved_login_receipt_unresolved_commit_does_not_repeat_transaction_body() {
    let mut f = Fixture::new("saved_login_receipt_commit_unknown").await;
    enable(&f).await;
    let admin = f.state.db.client().database("admin");
    let app_name = Uuid::new_v4().to_string();
    let mut options =
        mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.app_name = Some(app_name.clone());
    let monitor = f.monitor.clone();
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        if let CommandEvent::Started(event) = event
            && event.command.get_bool("autocommit") == Ok(false)
        {
            let collection = event.command.get_str(&event.command_name).unwrap_or("");
            monitor.lock().unwrap().transaction_commands.push((
                event.command_name,
                collection.to_owned(),
                event.command.get_document("lsid").unwrap().clone(),
                event.command.get_i64("txnNumber").unwrap(),
            ));
        }
    }));
    let client = mongodb::Client::with_options(options).unwrap();
    // Keep the original test client alive so its drop guard retains this DB.
    let db = client.database(f.state.db.name());
    let original = std::mem::replace(&mut f.state.db, db);
    admin
        .run_command(doc! {
            "configureFailPoint":"failCommand",
            "mode":{"times":3},
            "data":{
                "failCommands":["commitTransaction"],
                "appName":app_name,
                "errorCode":2,
                "errorLabels":["UnknownTransactionCommitResult"],
            },
        })
        .await
        .unwrap();
    let id = fresh_id();
    let payload = login("unknown commit");
    let (status, body) = REQUEST.scope((), create(&f, &id, &payload)).await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand", "mode":"off"})
        .await
        .unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "saved_login_create_retry");
    let transactions = f.snapshot_monitor().transaction_commands;
    assert_eq!(
        transactions
            .iter()
            .filter(|(command, coll, _, _)| command == "insert" && coll == RECEIPTS)
            .count(),
        1
    );
    let commits = transactions
        .iter()
        .filter(|(command, _, _, _)| command == "commitTransaction")
        .collect::<Vec<_>>();
    assert_eq!(commits.len(), 3);
    assert!(
        commits
            .iter()
            .all(|commit| commit.2 == commits[0].2 && commit.3 == commits[0].3)
    );
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert_eq!(created_intent_count(&f).await, 0);
    drop(original);
}

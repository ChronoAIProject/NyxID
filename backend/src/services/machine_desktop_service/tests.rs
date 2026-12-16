use super::*;
use nyxid_machine::desktop::DesktopControlWait;
#[tokio::test]
async fn display_control_is_independent_and_legacy_rows_keep_node_identity() {
    let db = crate::test_utils::connect_transaction_test_database("machine_display_control").await;
    // Node registration fences the live issuing account.
    db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(
            "owner",
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    let secure = open(&db, "owner", "machine", Some("thread")).await.unwrap();
    let dev = open_display(&db, "owner", "machine", Some("thread"), Display::Dev)
        .await
        .unwrap();
    let (_, token, _) = super::super::node_service::create_registration_token(
        &db,
        "owner",
        "context-machine",
        100,
        300,
    )
    .await
    .unwrap();
    let keys = crate::test_utils::test_encryption_keys();
    let (mut node, _, _) = super::super::node_service::register_node(&db, &keys, &token, None)
        .await
        .unwrap();
    node.id = "machine".into();
    node.machine = Some(nyxid_machine::MachineProfile {
        authority_versions: vec![2],
        separated: Some(nyxid_machine::context::Support {
            available: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    db.collection::<crate::models::node::Node>(crate::models::node::COLLECTION_NAME)
        .insert_one(node)
        .await
        .unwrap();
    for context in ["context-a", "context-b"] {
        db.collection::<bson::Document>(crate::models::machine_access::CONTEXTS)
            .insert_one(
                doc! {"_id": context, "node_id": "machine", "owner_id": "owner",
                "actor_id": "owner", "mode": "separated"},
            )
            .await
            .unwrap();
    }
    let context_secure = open_display_for_context(
        &db,
        "owner",
        "machine",
        Some("thread"),
        Some("context-a"),
        Display::Secure,
    )
    .await
    .unwrap();
    let context_dev = open_display_for_context(
        &db,
        "owner",
        "machine",
        Some("thread"),
        Some("context-b"),
        Display::Secure,
    )
    .await
    .unwrap();
    assert_ne!(secure.session_id, dev.session_id);
    assert_ne!(context_secure.id, context_dev.id);
    assert!(context_secure.id.contains("context-a"));
    assert_eq!(secure.id, Display::Secure.key("machine"));
    let context_a_owner = take(&db, &context_secure, "context-a-owner").await.unwrap();
    controlled(&db, &context_a_owner, "context-a-owner")
        .await
        .unwrap();
    assert!(
        agent_display_allowed_for_context(&db, "machine", Display::Secure, Some("context-a"))
            .await
            .is_err()
    );
    agent_display_allowed_for_context(&db, "machine", Display::Secure, Some("context-b"))
        .await
        .unwrap();
    assert_eq!(dev.node_id, "machine");
    let taken = take(&db, &dev, "viewer").await.unwrap();
    controlled(&db, &taken, "viewer").await.unwrap();
    agent_display_allowed(&db, "machine", Display::Secure)
        .await
        .unwrap();
    assert!(
        agent_display_allowed(&db, "machine", Display::Dev)
            .await
            .is_err()
    );
    assert!(
        agent_allowed(&db, "machine").await.is_err(),
        "shell/files must protect both desktops"
    );
    db.collection::<MachineDesktop>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":"machine"},
            doc! {"$unset":{"node_id":"","display":""}},
        )
        .await
        .unwrap();
    let rows = list(&db, "owner", Some("thread")).await.unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| row.node_id == "machine"));
    assert_eq!(
        rows.iter().filter(|row| row.context_id.is_none()).count(),
        2
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn controller_races_recover_without_releasing_agent_authority() {
    let db = crate::test_utils::connect_transaction_test_database("machine_desktop_control").await;
    let row = open(&db, "owner", "machine", Some("thread")).await.unwrap();
    agent_allowed(&db, "machine").await.unwrap();
    let requested = request(&db, &row, "Please sign in").await.unwrap();
    assert!(matches!(
        agent_allowed(&db, "machine").await,
        Err(AppError::MachineOwnerInControl)
    ));
    assert!(open(&db, "other", "machine", None).await.is_err());
    let (a, b) = tokio::join!(
        take(&db, &requested, "tab-a"),
        take(&db, &requested, "tab-b")
    );
    assert_ne!(a.is_ok(), b.is_ok(), "one controller wins atomically");
    let conflict = a.as_ref().err().or_else(|| b.as_ref().err());
    assert!(
        matches!(conflict, Some(AppError::MachineDesktopLeaseActive { retry_after_ms }) if (1..=40_000).contains(retry_after_ms))
    );
    let taken = a.or(b).unwrap();
    assert!(taken.reason.is_none());
    let viewer = taken.controller.as_deref().unwrap();
    assert!(controlled(&db, &taken, "wrong-tab").await.is_err());
    let owner = controlled(&db, &taken, viewer).await.unwrap();
    assert_eq!(
        owner.revision, taken.revision,
        "input uses the node's acknowledged revision"
    );
    assert!(release(&db, &owner, "wrong-tab", "done").await.is_err());
    let releasing = release(&db, &owner, viewer, "logged in").await.unwrap();
    assert!(agent_allowed(&db, "machine").await.is_err());
    let returned = returned(&db, &releasing).await.unwrap();
    assert_eq!(returned.revision, releasing.revision);
    assert_eq!(returned.handback_note.as_deref(), Some("logged in"));
    assert!(returned.reason.is_none());
    assert!(returned.revision > taken.revision);
    agent_allowed(&db, "machine").await.unwrap();
    // A replica dying between the durable claim and the node ack must be
    // recoverable by the human, while the agent remains locked out.
    let mut stalled = take(&db, &returned, "dead-tab").await.unwrap();
    let rows = db.collection::<MachineDesktop>(COLLECTION_NAME);
    for expiry in [
        bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1)),
        bson::DateTime::from_millis(i64::MIN),
        bson::DateTime::from_millis(i64::MAX),
    ] {
        rows.update_one(
            doc! {"_id": &stalled.id},
            doc! {"$set": {"controller_expires_at": expiry}},
        )
        .await
        .unwrap();
        let current = get(&db, &stalled.id).await.unwrap().unwrap();
        assert_eq!(
            control_wait(&current, "new-tab", Utc::now()),
            DesktopControlWait::None
        );
        assert!(agent_allowed(&db, "machine").await.is_err());
        let (a, b) = tokio::join!(
            take(&db, &current, "new-tab"),
            take(&db, &current, "other-tab")
        );
        assert_ne!(a.is_ok(), b.is_ok(), "one viewer claims the expired lease");
        let recovered = a.or(b).unwrap();
        assert_eq!(recovered.revision, stalled.revision + 1);
        assert!(
            controlled(&db, &stalled, stalled.controller.as_deref().unwrap())
                .await
                .is_err()
        );
        assert!(agent_allowed(&db, "machine").await.is_err());
        stalled = recovered;
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn machine_desktop_lease_wait_matches_the_persisted_transition_rules() {
    use DesktopControlWait::{LeaseActive, None as NoWait, Unavailable};
    use chrono::TimeZone;
    let db =
        crate::test_utils::connect_transaction_test_database("machine_desktop_lease_wait").await;
    let original = open(&db, "owner", "machine", None).await.unwrap();
    let mut row = original.clone();
    let expiry = Utc.timestamp_millis_opt(200_000).unwrap();
    row.controller = Some("controller".into());
    for status in ["owner", "taking", "returning"] {
        row.status = status.into();
        row.controller_expires_at = Some(expiry);
        assert_eq!(
            control_wait(&row, "other", expiry - Duration::microseconds(5)),
            LeaseActive { retry_after_ms: 1 }
        );
        assert_eq!(
            control_wait(&row, "other", expiry - Duration::seconds(80)),
            LeaseActive {
                retry_after_ms: 40_000
            }
        );
        assert_eq!(control_wait(&row, "other", expiry), NoWait);
        assert_eq!(
            control_wait(&row, "controller", expiry - Duration::seconds(1)),
            if status == "owner" {
                NoWait
            } else {
                LeaseActive {
                    retry_after_ms: 1_000,
                }
            }
        );
        row.controller_expires_at = None;
        assert_eq!(control_wait(&row, "other", expiry), Unavailable);
    }
    for status in ["agent", "requested"] {
        row.status = status.into();
        row.controller_expires_at = Some(expiry);
        assert_eq!(
            control_wait(&row, "other", expiry - Duration::seconds(1)),
            NoWait
        );
    }

    let taken = take(&db, &original, "controller").await.unwrap();
    let owner = controlled(&db, &taken, "controller").await.unwrap();
    let old_expiry = Utc::now() + Duration::seconds(2);
    let rows = db.collection::<MachineDesktop>(COLLECTION_NAME);
    rows.update_one(
        doc! {"_id": &owner.id},
        doc! {"$set":{"controller_expires_at":bson::DateTime::from_chrono(old_expiry)}},
    )
    .await
    .unwrap();
    assert!(refresh(&db, &owner, "other").await.unwrap().is_none());
    let renewed = refresh(&db, &owner, "controller").await.unwrap().unwrap();
    assert!(renewed > old_expiry);
    assert!(
        matches!(take(&db, &owner, "other").await, Err(AppError::MachineDesktopLeaseActive { retry_after_ms }) if retry_after_ms > 2000)
    );
    let mut replaced = owner.clone();
    replaced.session_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        take(&db, &replaced, "other").await,
        Err(AppError::Conflict(_))
    ));
    rows.update_one(
        doc! {"_id": &owner.id},
        doc! {"$unset":{"controller_expires_at":""}},
    )
    .await
    .unwrap();
    assert!(matches!(
        take(&db, &owner, "other").await,
        Err(AppError::Conflict(_))
    ));
    for invalid in [
        bson::Bson::String("invalid expiry".into()),
        bson::Bson::Array(vec![bson::DateTime::from_millis(i64::MIN).into()]),
    ] {
        rows.update_one(
            doc! {"_id": &owner.id},
            doc! {"$set":{"controller_expires_at":invalid}},
        )
        .await
        .unwrap();
        let current = get(&db, &owner.id).await.unwrap().unwrap();
        assert_eq!(control_wait(&current, "other", Utc::now()), Unavailable);
        assert!(matches!(
            take(&db, &owner, "other").await,
            Err(AppError::Conflict(_))
        ));
    }
    assert!(take(&db, &owner, "controller").await.is_ok());
    rows.update_one(
        doc! {"_id": &owner.id},
        doc! {"$set":{"controller_expires_at":bson::DateTime::from_millis(i64::MIN)}},
    )
    .await
    .unwrap();
    let current = get(&db, &owner.id).await.unwrap().unwrap();
    assert_eq!(control_wait(&current, "other", Utc::now()), NoWait);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn idle_viewers_do_not_reserve_an_org_machine_forever() {
    let db = crate::test_utils::connect_transaction_test_database("machine_desktop_idle").await;
    let row = open(&db, "admin-one", "machine", Some("thread-one"))
        .await
        .unwrap();
    db.collection::<MachineDesktop>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":"machine"},
            doc! {
                "$set":{
                    "updated_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(41))
                }
            },
        )
        .await
        .unwrap();
    assert!(list(&db, "admin-one", None).await.unwrap().is_empty());
    let next = open(&db, "admin-two", "machine", Some("thread-two"))
        .await
        .unwrap();
    assert_ne!(row.session_id, next.session_id);
    let taking = take(&db, &next, "tab").await.unwrap();
    controlled(&db, &taking, "tab").await.unwrap();
    db.collection::<MachineDesktop>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":"machine"},
            doc! {
                "$set":{
                    "updated_at":bson::DateTime::from_chrono(Utc::now()-Duration::hours(1))
                }
            },
        )
        .await
        .unwrap();
    assert!(
        open(&db, "admin-one", "machine", None).await.is_err(),
        "idle owner sessions never silently return to the agent"
    );
    db.drop().await.unwrap();
}

use super::*;
use crate::{
    models::{
        assistant_upload::AssistantUpload,
        user::{COLLECTION_NAME as USERS, UserType},
    },
    services::{
        assistant_nyxagent as engine, assistant_team_service as team,
        assistant_upload_service as uploads,
    },
    test_utils::{connect_transaction_test_database, test_app_state, test_auth_user, test_user},
};
use uuid::Uuid;

async fn fixture() -> (AppState, String, String) {
    let db = connect_transaction_test_database("upload_retention").await;
    let owner = Uuid::new_v4().to_string();
    db.collection(USERS)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let state = test_app_state(db);
    ensure_settings(&state.db).await.unwrap();
    let agent = team::ensure_nyxbot(&state.db, &owner).await.unwrap();
    let mut session = state.db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    let thread = team::create_thread_for(
        &state.db,
        &state.encryption_keys,
        &owner,
        &agent,
        "retention",
        &mut session,
    )
    .await
    .unwrap();
    session.commit_transaction().await.unwrap();
    (state, owner, thread.id)
}
async fn policy(state: &AppState, owner: &str, p: Policy) {
    Box::pin(update(
        &state.db,
        &AuditActor::from_auth_user(&test_auth_user(owner)),
        state.audit_chain_hmac_key.as_slice(),
        Some(p),
    ))
    .await
    .unwrap();
}
async fn root(
    state: &AppState,
    owner: &str,
    conversation: &str,
    mime: &str,
    bound: bool,
    age: Duration,
) -> String {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now() - age;
    let extracted = super::super::attachment_extraction::Extracted {
        pdf: None,
        content_type: mime.into(),
        text: "private extracted text".into(),
        sections: Vec::new(),
    };
    let keys = &state.encryption_keys;
    let mut row = AssistantUpload {
        filename_is_original: None,
        pdf: None,
        source: None,
        content_sha256: None,
        secret_context_versions: Default::default(),
        extracted_chars: None,
        id: id.clone(),
        origin: "user_upload".into(),
        user_id: owner.into(),
        conversation_id: conversation.into(),
        group_id: None,
        message_id: bound.then(|| Uuid::new_v4().to_string()),
        label: "private.txt".into(),
        content_type: mime.into(),
        size: 8,
        pages: 0,
        chunks: 2,
        text_encrypted: vec![],
        created_at: now,
        expires_at: None,
        bound_at: bound.then_some(now),
        reads: 0,
        coverage: Vec::new(),
    };
    row.text_encrypted = crate::crypto::record_field::encrypt(
        keys,
        ATTACHMENTS,
        &id,
        owner,
        "text_encrypted",
        &serde_json::to_vec(&extracted).unwrap(),
    )
    .await
    .unwrap();
    crate::services::credential_record_service::mark_version(
        &mut row.secret_context_versions,
        keys,
        "text_encrypted",
    );
    state
        .db
        .collection(ATTACHMENTS)
        .insert_one(row)
        .await
        .unwrap();
    for (i, bytes) in [b"abcd", b"efgh"].iter().enumerate() {
        let chunk_id = Uuid::new_v4().to_string();
        let index = i as i64;
        let encrypted = crate::services::assistant_record_service::encrypt_chunk(
            keys, &chunk_id, owner, &id, index, *bytes,
        )
        .await
        .unwrap();
        let mut versions = Default::default();
        crate::services::credential_record_service::mark_version(
            &mut versions,
            keys,
            "data_encrypted",
        );
        state.db.collection::<Document>(ATTACHMENTS).insert_one(doc! {
            "_id":chunk_id,"parent_attachment_id":&id,"user_id":owner,"conversation_id":conversation,"chunk_index":index,
            "secret_context_versions":bson::to_bson(&versions).unwrap(),
            "data_encrypted":bson::Binary {subtype:bson::spec::BinarySubtype::Generic,bytes:encrypted},
        }).await.unwrap();
    }
    id
}
async fn read(
    state: &AppState,
    owner: &str,
    conversation: &str,
    id: &str,
) -> AppResult<(String, zeroize::Zeroizing<Vec<u8>>)> {
    Box::pin(uploads::owner_read(
        &state.db,
        &state.encryption_keys,
        owner,
        conversation,
        id,
    ))
    .await
}
#[test]
fn defaults_bounds_and_legacy_binding_clock() {
    assert_eq!(Policy::default().pending_hours, 24);
    assert_eq!(Policy::default().tool_image_days, None);
    for hours in [0, 8761] {
        assert!(
            validate(&Policy {
                pending_hours: hours,
                ..Policy::default()
            })
            .is_err()
        );
    }
    for days in [0, 366] {
        assert!(
            validate(&Policy {
                image_days: days,
                ..Policy::default()
            })
            .is_err()
        );
        assert!(
            validate(&Policy {
                document_days: days,
                ..Policy::default()
            })
            .is_err()
        );
        assert!(
            validate(&Policy {
                tool_image_days: Some(days),
                ..Policy::default()
            })
            .is_err()
        );
    }
    validate(&Policy {
        pending_hours: 8760,
        image_days: 365,
        document_days: 1,
        tool_image_days: Some(365),
        ..Policy::default()
    })
    .unwrap();
    let now = Utc::now();
    let row = doc! {"origin":"user_upload","message_id":"m","content_type":"text/plain","created_at":bson::DateTime::from_chrono(now-Duration::days(40)),"expires_at":bson::DateTime::from_chrono(now+Duration::days(29))};
    assert!(!age_expired(&row, Policy::default(), now));
    assert!(age_expired(
        &row,
        Policy {
            document_days: 1,
            ..Policy::default()
        },
        now
    ));
}
#[tokio::test]
async fn current_policy_shortening_refuses_reads_before_sweep_and_refresh() {
    let (state, owner, thread) = fixture().await;
    let id = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        true,
        Duration::days(2),
    )
    .await;
    assert_eq!(
        read(&state, &owner, &thread, &id)
            .await
            .unwrap()
            .1
            .as_slice(),
        b"abcdefgh"
    );
    refresh(&state.db, &state.upload_retention).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            ..Policy::default()
        },
    )
    .await;
    assert_eq!(state.upload_retention.read().unwrap().settings.revision, 0);
    assert!(matches!(
        read(&state, &owner, &thread, &id).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert!(
        expired_ids(&state.db, &owner, std::slice::from_ref(&id))
            .await
            .unwrap()
            .contains(&id)
    );
    assert!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .is_some()
    );
    // Extending a policy can preserve bytes while they still exist.
    policy(&state, &owner, Policy::default()).await;
    assert!(read(&state, &owner, &thread, &id).await.is_ok());
}
#[tokio::test]
async fn pending_image_and_tool_retention_use_distinct_clocks() {
    let (state, owner, thread) = fixture().await;
    let pending = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        false,
        Duration::hours(2),
    )
    .await;
    let image = root(
        &state,
        &owner,
        &thread,
        "image/png",
        true,
        Duration::days(2),
    )
    .await;
    let tool = Uuid::new_v4().to_string();
    state.db.collection::<Document>(ATTACHMENTS).insert_one(doc! {"_id":&tool,"user_id":&owner,"conversation_id":&thread,"content_type":"image/png","created_at":bson::DateTime::from_chrono(Utc::now()-Duration::days(400))}).await.unwrap();
    let filter = doc! {"_id":&tool,"user_id":&owner,"conversation_id":&thread};
    require_available(&state.db, filter.clone()).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            pending_hours: 1,
            image_days: 1,
            tool_image_days: Some(365),
            ..Policy::default()
        },
    )
    .await;
    for id in [&pending, &image] {
        assert!(matches!(
            read(&state, &owner, &thread, id).await,
            Err(AppError::AssistantAttachmentExpired)
        ));
    }
    assert!(matches!(
        require_available(&state.db, filter).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
}

async fn tool_file_chunk(state: &AppState, owner: &str, thread: &str, parent: &str) {
    state.db.collection::<Document>(ATTACHMENTS).insert_one(doc! {
        "_id": Uuid::new_v4().to_string(), "user_id":owner,
        "conversation_id":thread, "group_id":bson::Bson::Null,
        "parent_attachment_id":parent, "chunk_index":0_i64,
        "data_encrypted":bson::Binary {subtype:bson::spec::BinarySubtype::Generic,bytes:vec![1,2,3]},
    }).await.unwrap();
}

#[tokio::test]
async fn private_file_expiry_keeps_not_found_precedence_before_and_after_cleanup() {
    let (state, owner, thread) = fixture().await;
    policy(
        &state,
        &owner,
        Policy {
            tool_image_days: Some(1),
            ..Default::default()
        },
    )
    .await;
    for source in [Some("cma"), Some("ordinary-producer"), None] {
        let id = tool_image(&state, &owner, &thread, "files", Duration::days(2)).await;
        if let Some(source) = source {
            state
                .db
                .collection::<Document>(ATTACHMENTS)
                .update_one(doc! {"_id":&id}, doc! {"$set":{"source":source}})
                .await
                .unwrap();
        }
        for swept in [false, true] {
            if swept {
                let root = state
                    .db
                    .collection::<Document>(ATTACHMENTS)
                    .find_one(doc! {"_id":&id})
                    .projection(projection())
                    .await
                    .unwrap()
                    .unwrap();
                let mut session = state.db.client().start_session().await.unwrap();
                session.start_transaction().await.unwrap();
                delete_root(&state.db, &mut session, &root).await.unwrap();
                session.commit_transaction().await.unwrap();
                let tomb = state
                    .db
                    .collection::<Document>(TOMBSTONES)
                    .find_one(doc! {"_id":&id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    tomb.get_bool("private_file").unwrap(),
                    source == Some("cma")
                );
                assert!(!tomb.contains_key("source"));
            }
            for bound in [None, Some(thread.as_str()), Some("nyxa-other")] {
                let result = engine::read_attachment_for_caller(
                    &state.db,
                    &state.encryption_keys,
                    &owner,
                    &thread,
                    &id,
                    bound,
                )
                .await;
                if source == Some("cma") && bound == Some("nyxa-other") {
                    assert!(matches!(result, Err(AppError::NotFound(_))));
                } else {
                    assert!(matches!(result, Err(AppError::AssistantAttachmentExpired)));
                }
            }
        }
    }
    let id = Uuid::new_v4().to_string();
    state
        .db
        .collection::<Document>(TOMBSTONES)
        .insert_one(doc! {
            "_id":&id,"user_id":&owner,"conversation_id":&thread,"origin":"tool",
        })
        .await
        .unwrap();
    for bound in [None, Some(thread.as_str()), Some("nyxa-other")] {
        let result = engine::read_attachment_for_caller(
            &state.db,
            &state.encryption_keys,
            &owner,
            &thread,
            &id,
            bound,
        )
        .await;
        if bound == Some("nyxa-other") {
            assert!(matches!(result, Err(AppError::NotFound(_))));
        } else {
            assert!(matches!(result, Err(AppError::AssistantAttachmentExpired)));
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn tool_file_retention_and_purge_share_tool_image_policy() {
    let (state, owner, thread) = fixture().await;
    let id = tool_image(&state, &owner, &thread, "files", Duration::days(2)).await;
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"content_type":"application/pdf","chunks":1}},
        )
        .await
        .unwrap();
    tool_file_chunk(&state, &owner, &thread, &id).await;
    let filter = doc! {"_id":&id,"user_id":&owner,"conversation_id":&thread};
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            ..Default::default()
        },
    )
    .await;
    require_available(&state.db, filter.clone()).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            tool_image_days: Some(1),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(
        require_available(&state.db, filter).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .count_documents(doc! {"$or":[{"_id":&id},{"parent_attachment_id":&id}]})
            .await
            .unwrap(),
        0
    );
    let live = tool_image(&state, &owner, &thread, "files", Duration::zero()).await;
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .update_one(
            doc! {"_id":&live},
            doc! {"$set":{"content_type":"application/pdf","chunks":1}},
        )
        .await
        .unwrap();
    tool_file_chunk(&state, &owner, &thread, &live).await;
    engine::delete(&state.db, &owner, &thread).await.unwrap();
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .count_documents(doc! {"user_id":owner})
            .await
            .unwrap(),
        0
    );
    state.db.drop().await.unwrap();
}
#[tokio::test]
async fn tool_file_group_and_owner_purge_remove_non_image_roots_and_chunks() {
    use crate::services::assistant_group_service as groups;
    let (state, owner, thread) = fixture().await;
    let agent = team::ensure_nyxbot(&state.db, &owner).await.unwrap();
    let group = groups::create(&state.db, &owner, "Files", &[agent.id], "user")
        .await
        .unwrap();
    state
        .db
        .collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(doc! {"_id":&thread}, doc! {"$set":{"group_id":&group.id}})
        .await
        .unwrap();
    for (conversation, group_purge) in [(thread.as_str(), true), ("personal-file-thread", false)] {
        let id = tool_image(&state, &owner, conversation, "files", Duration::zero()).await;
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"content_type":"application/pdf","chunks":1}},
            )
            .await
            .unwrap();
        tool_file_chunk(&state, &owner, conversation, &id).await;
        if group_purge {
            Box::pin(groups::delete(&state.db, &owner, &group.id))
                .await
                .unwrap();
        } else {
            crate::test_utils::accept_and_process_erasure_with_state(
                &state,
                &owner,
                &owner,
                Some(crate::services::admin_user_service::ACCOUNT_DELETION_POLICY_VERSION),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            state
                .db
                .collection::<Document>(ATTACHMENTS)
                .count_documents(doc! {"$or":[{"_id":&id},{"parent_attachment_id":&id}]})
                .await
                .unwrap(),
            0
        );
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn sweep_deletes_root_chunks_and_text_preserves_scoped_placeholder_and_is_idempotent() {
    let (state, owner, thread) = fixture().await;
    let id = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        true,
        Duration::days(2),
    )
    .await;
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            ..Policy::default()
        },
    )
    .await;
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .count_documents(doc! {"$or":[{"_id":&id},{"parent_attachment_id":&id}]})
            .await
            .unwrap(),
        0
    );
    let tomb = state
        .db
        .collection::<Document>(TOMBSTONES)
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    assert!(
        !tomb.contains_key("text_encrypted")
            && !tomb.contains_key("label")
            && !tomb.contains_key("data_encrypted")
    );
    assert!(matches!(
        read(&state, &owner, &thread, &id).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert!(matches!(
        engine::read_attachment(&state.db, &state.encryption_keys, &owner, &thread, &id).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert!(matches!(
        require_available(
            &state.db,
            doc! {"_id":&id,"user_id":"other","conversation_id":&thread}
        )
        .await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        require_available(
            &state.db,
            doc! {"_id":&id,"user_id":&owner,"conversation_id":"other"}
        )
        .await,
        Err(AppError::NotFound(_))
    ));
    assert_eq!(sweep(&state.db).await.unwrap(), 0);
    assert!(
        expired_ids(&state.db, &owner, std::slice::from_ref(&id))
            .await
            .unwrap()
            .contains(&id)
    );
    engine::delete(&state.db, &owner, &thread).await.unwrap();
    assert_eq!(
        state
            .db
            .collection::<Document>(TOMBSTONES)
            .count_documents(doc! {"user_id":&owner})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn cancelling_upload_deletion_during_get_more_preserves_chunks() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use tokio::sync::Notify;

    let _guard = crate::tests::BROKER_FAILPOINT.lock().await;
    let fixture = connect_transaction_test_database("upload_drop_get_more").await;
    let mut options =
        mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.app_name = Some(fixture.name().to_owned());
    let started = std::sync::Arc::new(Notify::new());
    let seen = started.clone();
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        if let CommandEvent::Started(command) = event
            && command.command_name == "getMore"
            && command.command.get_str("collection") == Ok(ATTACHMENTS)
        {
            seen.notify_one();
        }
    }));
    let client = mongodb::Client::with_options(options).unwrap();
    let db = client.database(fixture.name());
    let root = doc! { "_id": "root", "origin": "user_upload" };
    let uploads = db.collection::<Document>(ATTACHMENTS);
    uploads.insert_one(&root).await.unwrap();
    uploads
        .insert_many((0..101).map(|id| {
            doc! {
                "_id": id.to_string(), "parent_attachment_id": "root",
            }
        }))
        .await
        .unwrap();

    let mut session = client.start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    let admin = fixture.client().database("admin");
    admin
        .run_command(doc! {
            "configureFailPoint": "failCommand", "mode": {"times": 1},
            "data": {"failCommands": ["getMore"], "appName": fixture.name(),
                "blockConnection": true, "blockTimeMS": 1000},
        })
        .await
        .unwrap();
    tokio::select! {
        biased;
        () = started.notified() => {},
        result = delete_root(&db, &mut session, &root) => panic!("deletion finished before cancellation: {result:?}"),
    }
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    session.abort_transaction().await.unwrap();
    assert_eq!(
        uploads
            .count_documents(doc! {})
            .session(&mut session)
            .await
            .unwrap(),
        102
    );
    session.start_transaction().await.unwrap();
    delete_root(&db, &mut session, &root).await.unwrap();
    session.commit_transaction().await.unwrap();
    assert_eq!(uploads.count_documents(doc! {}).await.unwrap(), 0);
    fixture.drop().await.unwrap();
}

#[tokio::test]
async fn sweep_stale_lease_and_stale_policy_cannot_delete() {
    let (state, owner, thread) = fixture().await;
    let id = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        true,
        Duration::days(2),
    )
    .await;
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            ..Policy::default()
        },
    )
    .await;
    let runtime = cluster_lease_runtime();
    let old = runtime.acquire(&state.db, LEASE).await.unwrap().unwrap();
    assert_eq!(sweep(&state.db).await.unwrap(), 0);
    LeaseStore::release(&state.db, &old).await.unwrap();
    let fresh = runtime.acquire(&state.db, LEASE).await.unwrap().unwrap();
    assert!(!delete_fenced(&state.db, &old, &id).await.unwrap());
    policy(&state, &owner, Policy::default()).await;
    assert!(!delete_fenced(&state.db, &fresh, &id).await.unwrap());
    assert!(read(&state, &owner, &thread, &id).await.is_ok());
    LeaseStore::release(&state.db, &fresh).await.unwrap();
}
#[tokio::test]
async fn replicas_refresh_settings_and_reset_monotonically() {
    let (state, owner, _) = fixture().await;
    let other: Cache = Default::default();
    refresh(&state.db, &other).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            pending_hours: 2,
            ..Policy::default()
        },
    )
    .await;
    assert_eq!(other.read().unwrap().settings.policy, None);
    refresh(&state.db, &other).await.unwrap();
    assert_eq!(
        other.read().unwrap().settings.policy.unwrap().pending_hours,
        2
    );
    update(
        &state.db,
        &AuditActor::from_auth_user(&test_auth_user(&owner)),
        state.audit_chain_hmac_key.as_slice(),
        None,
    )
    .await
    .unwrap();
    refresh(&state.db, &other).await.unwrap();
    let snapshot = other.read().unwrap();
    assert_eq!(snapshot.settings.policy, None);
    assert_eq!(snapshot.settings.revision, 2);
    assert!(snapshot.refreshed_at.is_some());
}
#[tokio::test]
async fn first_turn_deletion_is_atomic_with_real_settlement_and_leaves_documents() {
    let (state, owner, thread) = fixture().await;
    policy(
        &state,
        &owner,
        Policy {
            images_delete_after_turn: true,
            ..Policy::default()
        },
    )
    .await;
    let image = root(
        &state,
        &owner,
        &thread,
        "image/png",
        false,
        Duration::zero(),
    )
    .await;
    let document = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        false,
        Duration::zero(),
    )
    .await;
    let row = Box::pin(engine::begin_turn(
        &state.db,
        &owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            conversation_id: Some(thread.clone()),
            attachment_ids: vec![image.clone(), document.clone()],
            text: "Read files".into(),
            agent_id: None,
            model: None,
            access_mode: None,
        },
        &state.encryption_keys,
    ))
    .await
    .unwrap();
    assert!(read(&state, &owner, &thread, &image).await.is_ok());
    Box::pin(engine::finish_turn(
        &state.db,
        &row,
        &row.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &engine::TurnResult {
            text: "done".into(),
            session_id: None,
            response_id: None,
            error: Some(engine::TurnError::new("cancelled")),
        },
    ))
    .await
    .unwrap();
    assert!(matches!(
        read(&state, &owner, &thread, &image).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .find_one(doc! {"_id":image})
            .await
            .unwrap()
            .is_none()
    );
    assert!(read(&state, &owner, &thread, &document).await.is_ok());
}
#[tokio::test]
async fn legacy_settled_images_expire_when_option_is_enabled_later() {
    let (state, owner, thread) = fixture().await;
    let image = root(
        &state,
        &owner,
        &thread,
        "image/png",
        true,
        Duration::hours(1),
    )
    .await;
    state.db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME).insert_one(doc! {"_id":Uuid::new_v4().to_string(),"user_id":&owner,"conversation_id":&thread,"turn_id":"previous","role":"user","created_at":bson::DateTime::now(),"attachments":[{"id":&image}]}).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            images_delete_after_turn: true,
            ..Policy::default()
        },
    )
    .await;
    assert!(matches!(
        read(&state, &owner, &thread, &image).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
}
#[tokio::test]
async fn ttl_migration_removes_only_attachment_ttl_and_is_repeatable() {
    let (state, _, _) = fixture().await;
    for name in [ATTACHMENTS, "assistant_upload_limits"] {
        state
            .db
            .collection::<Document>(name)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"expires_at":1})
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .expire_after(StdDuration::ZERO)
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
    }
    ensure_indexes(&state.db).await.unwrap();
    ensure_indexes(&state.db).await.unwrap();
    for (name, ttl_expected) in [(ATTACHMENTS, false), ("assistant_upload_limits", true)] {
        let indexes: Vec<_> = state
            .db
            .collection::<Document>(name)
            .list_indexes()
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(
            indexes
                .iter()
                .any(|i| i.options.as_ref().and_then(|o| o.expire_after).is_some()),
            ttl_expected
        );
    }
}
#[tokio::test]
async fn pending_expiry_is_not_retained_and_owner_purge_removes_tombstones() {
    let (state, owner, thread) = fixture().await;
    let pending = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        false,
        Duration::hours(25),
    )
    .await;
    root(
        &state,
        &owner,
        &thread,
        "text/plain",
        true,
        Duration::days(31),
    )
    .await;
    assert_eq!(sweep(&state.db).await.unwrap(), 2);
    assert!(
        state
            .db
            .collection::<Document>(TOMBSTONES)
            .find_one(doc! {"_id":pending})
            .await
            .unwrap()
            .is_none()
    );
    crate::test_utils::accept_and_process_erasure_with_state(
        &state,
        &owner,
        &owner,
        Some(crate::services::admin_user_service::ACCOUNT_DELETION_POLICY_VERSION),
    )
    .await
    .unwrap();
    assert_eq!(
        state
            .db
            .collection::<Document>(TOMBSTONES)
            .count_documents(doc! {"user_id":owner})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn upload_retention_tool_and_transcript_report_expiry_before_and_after_cleanup() {
    use crate::handlers::assistant_nyxagent as handlers;
    use axum::extract::{Path, Query, State};
    let (state, owner, thread) = fixture().await;
    let id = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        false,
        Duration::zero(),
    )
    .await;
    let row = Box::pin(engine::begin_turn(
        &state.db,
        &owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            conversation_id: Some(thread.clone()),
            attachment_ids: vec![id.clone()],
            text: "Read".into(),
            agent_id: None,
            model: None,
            access_mode: None,
        },
        &state.encryption_keys,
    ))
    .await
    .unwrap();
    let chat = super::super::assistant_acknowledgement_service::for_key(
        &state.db,
        &owner,
        Some(&row.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        uploads::read(
            &state.db,
            &state.encryption_keys,
            &chat,
            &serde_json::json!({"attachment_id":&id})
        )
        .await
        .is_ok()
    );
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"bound_at":bson::DateTime::from_chrono(Utc::now()-Duration::days(2))}},
        )
        .await
        .unwrap();
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            ..Policy::default()
        },
    )
    .await;
    for swept in [false, true] {
        if swept {
            assert_eq!(sweep(&state.db).await.unwrap(), 1);
        }
        let error = Box::pin(uploads::read(
            &state.db,
            &state.encryption_keys,
            &chat,
            &serde_json::json!({"attachment_id":&id}),
        ))
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::AssistantAttachmentExpired));
        assert!(error.to_string().contains("expired per retention policy"));
        let tool = super::super::assistant_account_tools::error_result(
            AppError::AssistantAttachmentExpired,
        );
        assert_eq!(tool.value["error_code"], 12101);
        assert!(tool.is_error);
        assert!(
            tool.value["message"]
                .as_str()
                .unwrap()
                .contains("expired per retention policy")
        );
        use axum::response::IntoResponse;
        assert_eq!(error.into_response().status(), axum::http::StatusCode::GONE);
        let result = Box::pin(handlers::history(
            State(state.clone()),
            test_auth_user(&owner),
            Path(thread.clone()),
            Query(Default::default()),
        ))
        .await
        .unwrap();
        let json = serde_json::to_value(result.0).unwrap();
        assert_eq!(json["messages"][0]["attachments"][0]["expired"], true);
    }
}

#[tokio::test]
async fn upload_retention_sweep_is_bounded_and_collects_legacy_orphan_chunks() {
    let (state, owner, thread) = fixture().await;
    let rows: Vec<_> = (0..BATCH + 1)
        .map(|i| {
            doc! {
                "_id":format!("root-{i:04}"), "origin":"user_upload", "user_id":&owner,
                "conversation_id":&thread, "content_type":"text/plain",
                "created_at":bson::DateTime::from_chrono(Utc::now()-Duration::hours(25)),
            }
        })
        .collect();
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .insert_many(rows)
        .await
        .unwrap();
    state.db.collection::<Document>(ATTACHMENTS).insert_one(doc! {"_id":"orphan","parent_attachment_id":"gone","user_id":&owner,"data_encrypted":"old TTL orphan"}).await.unwrap();
    assert_eq!(sweep(&state.db).await.unwrap(), BATCH as usize);
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
    assert_eq!(sweep(&state.db).await.unwrap(), 0);
}

#[tokio::test]
async fn upload_retention_audit_failure_rolls_back_policy() {
    let (state, owner, _) = fixture().await;
    let audit = crate::models::audit_log::COLLECTION_NAME;
    state
        .db
        .collection::<Document>(audit)
        .insert_one(doc! {"_id":"sentinel"})
        .await
        .unwrap();
    state.db.run_command(doc! {"collMod":audit,"validator":{"event_type":{"$ne":"admin_upload_retention_updated"}}}).await.unwrap();
    assert!(
        Box::pin(update(
            &state.db,
            &AuditActor::from_auth_user(&test_auth_user(&owner)),
            state.audit_chain_hmac_key.as_slice(),
            Some(Policy {
                pending_hours: 2,
                ..Policy::default()
            })
        ))
        .await
        .is_err()
    );
    assert_eq!(load(&state.db).await.unwrap().revision, 0);
    assert_eq!(load(&state.db).await.unwrap().policy, None);
}

#[tokio::test]
async fn upload_retention_group_placeholder_and_deletion_keep_scope() {
    use super::super::assistant_group_service as groups;
    use axum::extract::{Path, Query, State};
    let (state, owner, thread) = fixture().await;
    let agent = team::ensure_nyxbot(&state.db, &owner).await.unwrap();
    let group = groups::create(&state.db, &owner, "Files", &[agent.id], "user")
        .await
        .unwrap();
    let id = root(
        &state,
        &owner,
        &thread,
        "text/plain",
        false,
        Duration::zero(),
    )
    .await;
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .update_many(
            doc! {"$or":[{"_id":&id},{"parent_attachment_id":&id}]},
            doc! {"$set":{"conversation_id":"","group_id":&group.id}},
        )
        .await
        .unwrap();
    Box::pin(groups::append_with_uploads(
        &state.db,
        &owner,
        &group.id,
        "user",
        None,
        "Read",
        std::slice::from_ref(&id),
    ))
    .await
    .unwrap();
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"bound_at":bson::DateTime::from_chrono(Utc::now()-Duration::days(31))}},
        )
        .await
        .unwrap();
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
    assert!(matches!(
        read(&state, &owner, &group.id, &id).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert!(matches!(
        read(&state, &owner, &thread, &id).await,
        Err(AppError::NotFound(_))
    ));
    let history = Box::pin(crate::handlers::assistant_group::list_messages(
        State(state.clone()),
        test_auth_user(&owner),
        Path(group.id.clone()),
        Query(Default::default()),
    ))
    .await
    .unwrap();
    let attachment = history.0["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["attachments"].as_array().unwrap())
        .find(|attachment| attachment["id"] == id)
        .unwrap();
    assert_eq!(attachment["expired"], true);
    Box::pin(groups::delete(&state.db, &owner, &group.id))
        .await
        .unwrap();
    assert_eq!(
        state
            .db
            .collection::<Document>(TOMBSTONES)
            .count_documents(doc! {"group_id":group.id})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn machine_preview_retention_shortens_immediately_and_sweep_is_fenced() {
    let (state, owner, thread) = fixture().await;
    let id = Uuid::new_v4().to_string();
    let mut row = crate::models::assistant_attachment::AssistantAttachment {
        artifact: Default::default(),
        secret_context_versions: Default::default(),
        id: id.clone(),
        origin: "machine_preview".into(),
        user_id: owner.clone(),
        conversation_id: thread.clone(),
        turn_id: Uuid::new_v4().to_string(),
        content_type: "text/plain".into(),
        size: 7,
        chunks: 0,
        data_encrypted: vec![],
        created_at: Utc::now() - Duration::days(2),
    };
    crate::services::assistant_record_service::set_fixture_image_data(
        &state.encryption_keys,
        &mut row,
        b"preview",
    )
    .await;
    state
        .db
        .collection(ATTACHMENTS)
        .insert_one(row)
        .await
        .unwrap();
    let filter = doc! {"_id":&id,"user_id":&owner,"conversation_id":&thread};
    require_available(&state.db, filter.clone()).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(
        require_available(&state.db, filter.clone()).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    let runtime = cluster_lease_runtime();
    let old = runtime.acquire(&state.db, LEASE).await.unwrap().unwrap();
    LeaseStore::release(&state.db, &old).await.unwrap();
    let fresh = runtime.acquire(&state.db, LEASE).await.unwrap().unwrap();
    assert!(!delete_fenced(&state.db, &old, &id).await.unwrap());
    assert!(delete_fenced(&state.db, &fresh, &id).await.unwrap());
    assert!(!delete_fenced(&state.db, &fresh, &id).await.unwrap());
    assert!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        require_available(&state.db, filter).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    LeaseStore::release(&state.db, &fresh).await.unwrap();
    state.db.drop().await.unwrap();
}

/// A tool image attachment (the source of channel image deliveries), with
/// the given age; bytes are encrypted like the real writer's.
async fn tool_image(
    state: &AppState,
    owner: &str,
    conversation: &str,
    turn: &str,
    age: Duration,
) -> String {
    let id = Uuid::new_v4().to_string();
    let mut image = crate::models::assistant_attachment::AssistantAttachment {
        id: id.clone(),
        origin: "tool".into(),
        user_id: owner.into(),
        conversation_id: conversation.into(),
        turn_id: turn.into(),
        content_type: "image/png".into(),
        size: 4,
        chunks: 0,
        data_encrypted: vec![],
        secret_context_versions: Default::default(),
        artifact: Default::default(),
        created_at: Utc::now() - age,
    };
    crate::services::assistant_record_service::set_fixture_image_data(
        &state.encryption_keys,
        &mut image,
        b"png!",
    )
    .await;
    state
        .db
        .collection(ATTACHMENTS)
        .insert_one(image)
        .await
        .unwrap();
    id
}

/// #1884 claim v2 lifetime: claims live exactly as long as their source
/// image. Retention deletes an expired tool image together with every one of
/// its audience claims, in the same fenced transaction; a stale holder
/// deletes neither, and claims of live images are never touched.
#[tokio::test]
async fn expired_tool_image_deletion_removes_every_audience_claim_and_keeps_live_ones() {
    use super::super::channel_image_delivery as images;
    use crate::models::nyxbot_image_delivery::{COLLECTION_NAME as CLAIMS, ImageDeliveryState};
    let (state, owner, thread) = fixture().await;
    let old = tool_image(&state, &owner, &thread, "turn-old", Duration::days(400)).await;
    let live = tool_image(&state, &owner, &thread, "turn-live", Duration::zero()).await;
    let audiences = [
        "bot\u{1f}chat-a\u{1f}",
        "bot\u{1f}chat-a\u{1f}42",
        "bot\u{1f}chat-b\u{1f}",
    ];
    for audience in audiences {
        let images::ImageClaim::Dispatch { id, attempt } =
            images::claim(&state.db, &owner, &thread, &old, audience)
                .await
                .unwrap()
        else {
            panic!("fresh audience claim")
        };
        images::finish(&state.db, &id, &attempt, ImageDeliveryState::Sent, None)
            .await
            .unwrap();
    }
    for audience in &audiences[..2] {
        images::claim(&state.db, &owner, &thread, &live, audience)
            .await
            .unwrap();
    }
    let claims = state.db.collection::<Document>(CLAIMS);
    let attachments = state.db.collection::<Document>(ATTACHMENTS);
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &old})
            .await
            .unwrap(),
        3
    );
    policy(
        &state,
        &owner,
        Policy {
            tool_image_days: Some(365),
            ..Policy::default()
        },
    )
    .await;
    // A stale lease holder deletes nothing: source and claims stay together.
    let runtime = cluster_lease_runtime();
    let stale = runtime.acquire(&state.db, LEASE).await.unwrap().unwrap();
    LeaseStore::release(&state.db, &stale).await.unwrap();
    assert!(!delete_fenced(&state.db, &stale, &old).await.unwrap());
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &old})
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        attachments
            .count_documents(doc! {"_id": &old})
            .await
            .unwrap(),
        1
    );
    // The sweep deletes the expired source with all of its audience claims.
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &old})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        attachments
            .count_documents(doc! {"_id": &old})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &live})
            .await
            .unwrap(),
        2
    );
    assert_eq!(claims.count_documents(doc! {}).await.unwrap(), 2);
    // A later sender finds neither a claim nor a source: nothing is resent.
    assert!(
        images::read(&state.db, &owner, &old, audiences[0])
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !images::source_exists(&state.db, &owner, &thread, "turn-old", &old)
            .await
            .unwrap()
    );
    assert_eq!(sweep(&state.db).await.unwrap(), 0);
    assert_eq!(claims.count_documents(doc! {}).await.unwrap(), 2);
    state.db.drop().await.unwrap();
}

/// #1884 orphan-claim sweep: the sweep pages claims by unique id on the
/// existing retention cadence, persists `image_claim_cursor` in the lease
/// checkpoint between pages, resumes from it (also for a replacement
/// holder), resets it after a completed pass, and never touches claims of
/// a live source.
#[tokio::test]
async fn image_claim_cursor_round_trips_the_lease_checkpoint_across_pages_and_holders() {
    use super::super::channel_image_delivery as images;
    use crate::models::{
        coordination::{CoordinationHolder, LEASE_COLLECTION_NAME},
        nyxbot_image_delivery::COLLECTION_NAME as CLAIMS,
    };
    let (state, owner, thread) = fixture().await;
    let live = tool_image(&state, &owner, &thread, "turn-live", Duration::zero()).await;
    let late = tool_image(&state, &owner, &thread, "turn-late", Duration::zero()).await;
    // Claims whose source was deleted before (or crashed before) any sweep.
    let gone = Uuid::new_v4().to_string();
    for i in 0..(BATCH as usize + 5) {
        images::claim(
            &state.db,
            &owner,
            &thread,
            &gone,
            &format!("bot\u{1f}gone-{i}\u{1f}"),
        )
        .await
        .unwrap();
    }
    for i in 0..10 {
        for (image, label) in [(&live, "live"), (&late, "late")] {
            images::claim(
                &state.db,
                &owner,
                &thread,
                image,
                &format!("bot\u{1f}{label}-{i}\u{1f}"),
            )
            .await
            .unwrap();
        }
    }
    let claims = state.db.collection::<Document>(CLAIMS);
    let ids_of = |filter: Document| {
        let claims = claims.clone();
        async move {
            let rows: Vec<Document> = claims
                .find(filter)
                .projection(doc! {"_id": 1})
                .sort(doc! {"_id": 1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            rows.iter()
                .map(|row| row.get_str("_id").unwrap().to_owned())
                .collect::<Vec<String>>()
        }
    };
    let all = ids_of(doc! {}).await;
    assert_eq!(all.len(), BATCH as usize + 25);
    let page_one: HashSet<String> = all[..BATCH as usize].iter().cloned().collect();
    let expected_cursor = all[BATCH as usize - 1].clone();
    let gone_ids = ids_of(doc! {"attachment_id": &gone}).await;
    let late_ids = ids_of(doc! {"attachment_id": &late}).await;
    // Pass 1, page 1: the page's orphans go, the cursor is persisted on the
    // lease record even though the lease itself is released afterwards.
    sweep(&state.db).await.unwrap();
    let checkpoint_cursor = || {
        let leases = state.db.collection::<Document>(LEASE_COLLECTION_NAME);
        async move {
            leases
                .find_one(doc! {"_id": LEASE})
                .await
                .unwrap()
                .expect("lease record retained with its checkpoint")
                .get_document("checkpoint")
                .unwrap()
                .get_str("image_claim_cursor")
                .unwrap()
                .to_owned()
        }
    };
    assert_eq!(checkpoint_cursor().await, expected_cursor);
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &gone})
            .await
            .unwrap() as usize,
        gone_ids.iter().filter(|id| !page_one.contains(*id)).count()
    );
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &live})
            .await
            .unwrap(),
        10
    );
    // A replacement holder (a restarted replica) reads the same checkpoint
    // before taking over the pass.
    let replacement = LeaseStore::acquire(
        &state.db,
        LEASE,
        &CoordinationHolder {
            instance_id: "replacement".into(),
            generation_id: "1".into(),
        },
        std::time::Duration::from_secs(30),
    )
    .await
    .unwrap()
    .expect("a released lease is claimable by another holder");
    let checkpoint = LeaseStore::load_checkpoint(&state.db, &replacement)
        .await
        .unwrap()
        .expect("checkpoint survives the holder change");
    assert_eq!(
        checkpoint
            .as_document()
            .unwrap()
            .get_str("image_claim_cursor")
            .unwrap(),
        expected_cursor
    );
    LeaseStore::release(&state.db, &replacement).await.unwrap();
    // The late source disappears mid-pass. Its claims behind the cursor are
    // not revisited by the resumed pass; the ones ahead of it are collected.
    state
        .db
        .collection::<Document>(ATTACHMENTS)
        .delete_one(doc! {"_id": &late})
        .await
        .unwrap();
    let behind = late_ids.iter().filter(|id| **id <= expected_cursor).count();
    sweep(&state.db).await.unwrap();
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &gone})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &late})
            .await
            .unwrap() as usize,
        behind
    );
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &live})
            .await
            .unwrap(),
        10
    );
    // The pass completed: the cursor resets, and the next pass starts over
    // and collects what the first pass could not see.
    assert_eq!(checkpoint_cursor().await, "");
    sweep(&state.db).await.unwrap();
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &late})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        claims
            .count_documents(doc! {"attachment_id": &live})
            .await
            .unwrap(),
        10
    );
    assert_eq!(checkpoint_cursor().await, "");
    state.db.drop().await.unwrap();
}

#[path = "assistant_group_image_cleanup_tests.rs"]
mod group_image_cleanup;

#[tokio::test]
async fn pdf_derived_pages_inherit_document_expiry_and_are_purged_with_root() {
    let (state, owner, thread) = fixture().await;
    let id = root(
        &state,
        &owner,
        &thread,
        "application/pdf",
        true,
        Duration::days(2),
    )
    .await;
    let child = Uuid::new_v4().to_string();
    state.db.collection::<Document>(ATTACHMENTS).insert_one(doc!{"_id":&child,"origin":"pdf_page","parent_attachment_id":&id,"user_id":&owner,"conversation_id":&thread,"content_type":"image/jpeg","created_at":bson::DateTime::now(),"data_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![1,2,3]}}).await.unwrap();
    policy(
        &state,
        &owner,
        Policy {
            document_days: 1,
            image_days: 365,
            tool_image_days: None,
            ..Policy::default()
        },
    )
    .await;
    assert!(matches!(
        require_available(&state.db, doc! {"_id":&child}).await,
        Err(AppError::AssistantAttachmentExpired)
    ));
    assert_eq!(sweep(&state.db).await.unwrap(), 1);
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTACHMENTS)
            .count_documents(doc! {"$or":[{"_id":&id},{"parent_attachment_id":&id}]})
            .await
            .unwrap(),
        0
    );
    assert!(
        require_available(&state.db, doc! {"_id":&child})
            .await
            .is_err()
    );
    assert_eq!(sweep(&state.db).await.unwrap(), 0);
    state.db.drop().await.unwrap();
}

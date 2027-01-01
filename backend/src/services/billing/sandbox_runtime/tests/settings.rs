use super::*;
use crate::{
    models::{
        audit_log::COLLECTION_NAME as AUDIT_LOG,
        sandbox_billing_settings::COLLECTION_NAME as SETTINGS,
    },
    services::{audit_service::AuditActor, billing::sandbox_settings},
};
use futures::TryStreamExt;
use tokio::sync::Notify;

async fn validation_fixture(name: &str) -> (Fixture, Arc<Notify>) {
    use mongodb::event::{EventHandler, command::CommandEvent};

    let aborted = Arc::new(Notify::new());
    let signal = aborted.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        name,
        EventHandler::callback(move |event| {
            if let CommandEvent::Succeeded(command) = event
                && command.command_name == "abortTransaction"
            {
                signal.notify_waiters();
            }
        }),
    )
    .await;
    (fixture_with_database(db).await, aborted)
}

async fn assert_invalid_producer(f: &Fixture, revision: i64, aborted: &Notify) {
    // Validation returns after writing the service fence. Dropping the session
    // schedules rollback, so wait for it before the next case writes that row.
    let rollback = aborted.notified();
    let result = set_producer(f, Some(&f.producer.id), revision).await;
    assert!(
        matches!(result, Err(AppError::ValidationError(_))),
        "{result:?}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), rollback)
        .await
        .expect("producer rejection must release the service fence");
}

async fn set_producer(
    f: &Fixture,
    producer: Option<&str>,
    revision: i64,
) -> AppResult<crate::models::sandbox_billing_settings::SandboxBillingSettings> {
    sandbox_settings::update(
        &f.db,
        &f.producer.service_id,
        producer,
        revision,
        Default::default(),
        &AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&f.owner)),
        super::super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY.as_slice(),
    )
    .await
}

#[tokio::test]
async fn producer_settings_are_audited_protected_and_revision_fenced() {
    let f = fixture("sandbox_settings_revision").await;
    let input = request(&f, 60).await;
    let cleared = set_producer(&f, None, 1).await.unwrap();
    assert_eq!(cleared.revision, 2);
    assert!(
        authorize_producer(&f.db, &f.producer.id, WRITE_SCOPE, &f.producer.token_jti)
            .await
            .is_err()
    );
    assert!(matches!(
        f.billing.reserve_sandbox_window(&f.producer, input).await,
        Err(AppError::Forbidden(_))
    ));
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    assert!(matches!(
        set_producer(&f, Some(&f.producer.id), 1).await,
        Err(AppError::Conflict(_))
    ));
    let saved = set_producer(&f, Some(&f.producer.id), 2).await.unwrap();
    assert_eq!(saved.revision, 3);
    let account =
        f.db.collection::<Document>("service_accounts")
            .find_one(doc! {"_id": &f.producer.id})
            .await
            .unwrap()
            .unwrap();
    assert!(account.get_bool("platform_protected").unwrap());
    let audits: Vec<Document> =
        f.db.collection::<Document>(AUDIT_LOG)
            .find(doc! {"event_type":"sandbox_billing_producer_updated"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
    assert_eq!(audits.len(), 2);
    assert!(
        audits
            .iter()
            .all(|a| a.contains_key("seq") && a.contains_key("entry_hash"))
    );
    let fresh = authorize_producer(&f.db, &f.producer.id, WRITE_SCOPE, &f.producer.token_jti)
        .await
        .unwrap();
    assert_eq!(fresh.settings_revision, 3);
    let quote = f
        .billing
        .quote_sandbox(
            &fresh,
            &f.owner,
            &format!("sbx_{}", Uuid::new_v4().simple()),
            allocation(),
        )
        .await
        .unwrap();
    assert_eq!(quote.service_id, saved.service_id);
}

#[tokio::test]
async fn producer_settings_require_paid_window_scope_or_both_raw_scopes() {
    use crate::services::billing::sandbox_usage;

    let (f, aborted) = validation_fixture("sandbox_settings_scope_options").await;
    let accounts = f.db.collection::<Document>("service_accounts");
    let cleared = set_producer(&f, None, 1).await.unwrap();
    let raw_scopes = format!(
        "{}\t\n {}",
        sandbox_usage::READ_SCOPE,
        sandbox_usage::WRITE_SCOPE
    );
    for (scopes, purpose, active) in [
        (sandbox_usage::READ_SCOPE, "general", true),
        (sandbox_usage::WRITE_SCOPE, "general", true),
        ("proxy", "general", true),
        ("billing:*", "general", true),
        (raw_scopes.as_str(), "general", false),
        (raw_scopes.as_str(), "curation", true),
    ] {
        accounts
            .update_one(
                doc! {"_id": &f.producer.id},
                doc! {"$set": {"allowed_scopes": scopes, "purpose": purpose, "is_active": active}},
            )
            .await
            .unwrap();
        assert_invalid_producer(&f, cleared.revision, &aborted).await;
    }
    let mut revision = cleared.revision;
    for scopes in [WRITE_SCOPE, raw_scopes.as_str()] {
        accounts
            .update_one(
                doc! {"_id": &f.producer.id},
                doc! {"$set": {"allowed_scopes": scopes, "purpose": "general", "is_active": true}},
            )
            .await
            .unwrap();
        let saved = set_producer(&f, Some(&f.producer.id), revision)
            .await
            .unwrap();
        assert_eq!(saved.revision, revision + 1);
        assert_eq!(
            saved.authorized_producer_service_account_id.as_deref(),
            Some(f.producer.id.as_str())
        );
        revision = set_producer(&f, None, saved.revision)
            .await
            .unwrap()
            .revision;
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn producer_changes_preserve_unreported_windows_and_existing_fences() {
    let f = fixture("sandbox_settings_liability").await;
    let input = request(&f, 2).await;
    let window = f
        .billing
        .reserve_sandbox_window(&f.producer, input)
        .await
        .unwrap();
    assert!(matches!(
        set_producer(&f, None, 1).await,
        Err(AppError::Conflict(_))
    ));
    for update in [
        doc! {"purpose":"curation"},
        doc! {"allowed_scopes":"proxy"},
        doc! {"credential_generation":1_i64},
        doc! {"is_active":false},
    ] {
        f.db.collection::<Document>("service_accounts")
            .update_one(doc! {"_id":&f.producer.id}, doc! {"$set":update})
            .await
            .unwrap();
        let past = elapsed(&f, window.clone()).await;
        assert!(matches!(
            f.billing
                .finalize_sandbox_window(&f.producer, evidence(&past))
                .await,
            Err(AppError::Forbidden(_))
        ));
        f.db.collection::<Document>("service_accounts").update_one(doc! {"_id":&f.producer.id}, doc! {"$set":{"purpose":"general","allowed_scopes":WRITE_SCOPE,"credential_generation":0_i64,"is_active":true}}).await.unwrap();
    }
    let past = elapsed(&f, window).await;
    f.billing
        .finalize_sandbox_window(&f.producer, evidence(&past))
        .await
        .unwrap();
    assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    set_producer(&f, None, 1).await.unwrap();
}

#[tokio::test]
async fn producer_settings_fail_closed_and_audit_failure_rolls_back() {
    let (f, aborted) = validation_fixture("sandbox_settings_audit").await;
    f.db.collection::<Document>(SETTINGS)
        .delete_many(doc! {})
        .await
        .unwrap();
    assert!(
        authorize_producer(&f.db, &f.producer.id, WRITE_SCOPE, &f.producer.token_jti)
            .await
            .is_err()
    );
    for update in [
        doc! {"purpose":"catalog_editor"},
        doc! {"allowed_scopes":"proxy"},
        doc! {"is_active":false},
    ] {
        f.db.collection::<Document>("service_accounts")
            .update_one(doc! {"_id":&f.producer.id}, doc! {"$set":update})
            .await
            .unwrap();
        assert_invalid_producer(&f, 0, &aborted).await;
        f.db.collection::<Document>("service_accounts")
            .update_one(
                doc! {"_id":&f.producer.id},
                doc! {"$set":{"purpose":"general","allowed_scopes":WRITE_SCOPE,"is_active":true}},
            )
            .await
            .unwrap();
    }
    f.db.run_command(doc! {"collMod":AUDIT_LOG,"validator":{"event_type":{"$ne":"sandbox_billing_producer_updated"}}}).await.unwrap();
    assert!(matches!(
        set_producer(&f, Some(&f.producer.id), 0).await,
        Err(AppError::DatabaseError(_))
    ));
    assert!(
        sandbox_settings::load(&f.db, &f.producer.service_id)
            .await
            .unwrap()
            .is_none()
    );
    let account =
        f.db.collection::<Document>("service_accounts")
            .find_one(doc! {"_id": &f.producer.id})
            .await
            .unwrap()
            .unwrap();
    assert!(!account.get_bool("platform_protected").unwrap_or(false));
    assert_eq!(
        f.db.collection::<Document>(AUDIT_LOG)
            .count_documents(doc! {"event_type":"sandbox_billing_producer_updated"})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn catalog_resolution_rejects_missing_inactive_or_ambiguous_cma() {
    let f = fixture("sandbox_catalog_resolution").await;
    let service_id = f.producer.service_id.clone();
    f.db.collection::<Document>("downstream_services")
        .update_one(doc! {"_id":&service_id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(sandbox_settings::resolve_service(&f.db).await.is_err());
    f.db.collection::<Document>("downstream_services")
        .update_one(doc! {"_id":&service_id}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    let mut duplicate = sandbox_settings::resolve_service(&f.db).await.unwrap();
    duplicate.id = Uuid::new_v4().to_string();
    f.db.collection::<Document>("downstream_services")
        .drop_indexes()
        .await
        .unwrap();
    f.db.collection::<DownstreamService>("downstream_services")
        .insert_one(duplicate)
        .await
        .unwrap();
    assert!(sandbox_settings::resolve_service(&f.db).await.is_err());
    f.db.collection::<crate::models::sandbox_billing_settings::SandboxBillingSettings>(SETTINGS)
        .insert_one(
            crate::models::sandbox_billing_settings::SandboxBillingSettings {
                standing_receiver_client_id: None,
                standing_low_limit_credits: None,
                selected_policy_id: None,
                service_id: Uuid::new_v4().to_string(),
                authorized_producer_service_account_id: Some(f.producer.id.clone()),
                revision: 1,
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();
    assert!(
        authorize_producer(&f.db, &f.producer.id, WRITE_SCOPE, &f.producer.token_jti)
            .await
            .is_err()
    );
    f.db.collection::<Document>("downstream_services")
        .delete_many(doc! {})
        .await
        .unwrap();
    assert!(sandbox_settings::resolve_service(&f.db).await.is_err());
}

#[tokio::test]
async fn producer_setting_change_and_window_admission_cannot_both_commit() {
    let f = fixture("sandbox_settings_admission_race").await;
    let input = request(&f, 60).await;
    let (changed, admitted) = tokio::join!(
        set_producer(&f, None, 1),
        f.billing.reserve_sandbox_window(&f.producer, input),
    );
    assert!(!(changed.is_ok() && admitted.is_ok()));
    let saved = sandbox_settings::load(&f.db, &f.producer.service_id)
        .await
        .unwrap()
        .unwrap();
    let windows =
        f.db.collection::<Document>(WINDOW_COLLECTION)
            .count_documents(doc! {})
            .await
            .unwrap();
    if changed.is_ok() {
        assert!(saved.authorized_producer_service_account_id.is_none());
        assert_eq!(windows, 0);
        assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    } else if admitted.is_ok() {
        assert_eq!(
            saved.authorized_producer_service_account_id.as_deref(),
            Some(f.producer.id.as_str())
        );
        assert_eq!(windows, 1);
        assert!(wallet(&f).await.reserved_credits > Credits::ZERO);
    } else {
        // MongoDB may abort both conflicting transactions; neither may leave
        // a changed authority or partially funded window behind.
        assert_eq!(saved.revision, 1);
        assert_eq!(windows, 0);
        assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
    }
}

#[tokio::test]
async fn standing_settings_require_active_receiver_preserve_omissions_and_allow_disable() {
    let f = fixture("sandbox_standing_settings").await;
    let id = Uuid::new_v4().to_string();
    let clients = f.db.collection::<Document>("oauth_clients");
    clients
        .insert_one(doc! {"_id":&id,"is_active":false,"identity_event_generation":"current"})
        .await
        .unwrap();
    f.db.collection::<Document>("service_accounts")
        .update_one(doc!{"_id":f.producer.id()},doc!{"$set":{"allowed_scopes":"billing:sandbox-usage:read billing:sandbox-usage:write"}}).await.unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&f.owner));
    let save = |receiver, limit, revision| {
        sandbox_settings::update(
            &f.db,
            &f.service.id,
            Some(f.producer.id()),
            revision,
            sandbox_settings::StandingUpdate { receiver, limit },
            &actor,
            super::super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY.as_slice(),
        )
    };
    let receiver = Some(Some(id.clone()));
    let limit = Some(Credits::from_pico(123).unwrap());
    assert!(save(receiver.clone(), Some(limit), 1).await.is_err());
    clients
        .update_one(doc! {"_id":&id}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    assert!(save(receiver.clone(), None, 1).await.is_err());
    assert!(
        save(receiver.clone(), Some(Some(Credits::ZERO)), 1)
            .await
            .is_err()
    );
    let saved = save(receiver, Some(limit), 1).await.unwrap();
    assert_eq!(saved.revision, 2);
    let unchanged = save(None, None, 2).await.unwrap();
    assert_eq!(unchanged.revision, 2);
    assert_eq!(unchanged.standing_receiver_client_id, Some(id));
    assert_eq!(unchanged.standing_low_limit_credits, limit);
    let wallets = f.db.collection::<Document>(WALLETS);
    let periods = vec![doc! {"start_ms":1_i64,"end_ms":2_i64}];
    wallets
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{
                "cma_crossing":{"at_ms":3_i64,"token":Uuid::new_v4().to_string()},
                "cma_restrictions":periods.clone(),
            }},
        )
        .await
        .unwrap();
    let disabled = save(Some(None), Some(None), 2).await.unwrap();
    let saved = wallets
        .find_one(doc! {"owner_id":&f.owner})
        .await
        .unwrap()
        .unwrap();
    assert!(!saved.contains_key("cma_crossing"));
    assert_eq!(
        saved.get("cma_restrictions"),
        Some(&bson::to_bson(&periods).unwrap())
    );
    assert_eq!(disabled.revision, 3);
    assert_eq!(disabled.standing_receiver_client_id, None);
    assert_eq!(disabled.standing_low_limit_credits, None);
    f.db.drop().await.unwrap();
}

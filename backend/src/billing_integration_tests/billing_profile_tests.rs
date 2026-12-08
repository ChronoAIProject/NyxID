use super::*;
use crate::handlers::billing::{self, ProvisionWalletRequest};
use crate::models::billing_profile::{BillingCustomerType, BillingProfileSyncStatus};
use crate::services::audit_service::AuditActor;
use crate::services::billing::{
    lago_client::{LagoClient, LagoCustomerProfileSync, LagoProfileSyncOutcome},
    profile::{self, ProfileUpdate},
};
use axum::extract::{Query, State};
use bson::Document;
use futures::TryStreamExt;

fn company() -> ProfileUpdate {
    serde_json::from_value(serde_json::json!({"customer_type":"company","legal_name":" Example Pte Ltd ","registration_number":"202600001A","tax_id":null,"address":{"country":"sg","line1":"1 Test Street"}})).unwrap()
}
#[test]
fn profile_validation_optional_tax_clear_and_redaction() {
    let p = company().validate().unwrap();
    assert_eq!(p.legal_name.as_deref(), Some("Example Pte Ltd"));
    assert_eq!(p.address.as_ref().unwrap().country, "SG");
    assert!(p.tax_id.is_none());
    assert!(!format!("{p:?}").contains("Example"));
    assert!(
        serde_json::from_value::<ProfileUpdate>(
            serde_json::json!({"customer_type":"company","tax_codes":["free"]})
        )
        .is_err()
    );
    assert!(
        ProfileUpdate {
            legal_name: None,
            ..company()
        }
        .validate()
        .is_err()
    );
    let clear: ProfileUpdate =
        serde_json::from_value(serde_json::json!({"customer_type":"individual"})).unwrap();
    assert!(clear.validate().unwrap().address.is_none());
}
#[tokio::test]
async fn profile_before_wallet_readonly_retry_version_and_erasure_fence() {
    let db = crate::test_utils::connect_transaction_test_database("b2608p").await;
    let owner = insert_owner(&db).await;
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    let empty = billing::get_profile(
        State(state.clone()),
        crate::test_utils::test_auth_user(&owner),
        Query(ProvisionWalletRequest { owner_id: None }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(empty.version, 0);
    assert_eq!(
        empty.lago_sync_status,
        BillingProfileSyncStatus::NotProvisioned
    );
    assert_eq!(
        db.collection::<Document>(crate::models::billing_profile::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let p = profile::save(
        &db,
        &owner,
        company(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    assert_eq!(p.version, 1);
    assert_eq!(p.customer_type, BillingCustomerType::Company);
    assert!(p.tax_id.is_none());
    assert!(state.billing.get_wallet(&owner).await.unwrap().is_none());
    let before = bson::to_document(&p).unwrap();
    let after = state.billing.sync_profile(&owner).await.unwrap().unwrap();
    assert_eq!(before, bson::to_document(&after).unwrap());
    let wallet = state.billing.ensure_wallet(&owner).await.unwrap();
    assert!(wallet.created);
    let p = profile::get(&db, &owner).await.unwrap().unwrap();
    assert_eq!(p.lago_sync_status, BillingProfileSyncStatus::PendingRetry); // fake does not support sync
    assert_eq!(p.version, 1);
    let p2 = profile::save(
        &db,
        &owner,
        serde_json::from_value(serde_json::json!({"customer_type":"individual"})).unwrap(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    assert_eq!(p2.version, 2);
    assert!(p2.legal_name.is_none());
    assert!(p2.address.is_none());
    assert!(
        p.sync_claim_id.is_none(),
        "unsupported sync is a definite pre-write failure"
    );
    assert!(p2.sync_claim_id.is_none());
    let audits: Vec<Document> = db
        .collection::<Document>(AUDIT_LOG)
        .find(doc! {"event_type":"billing_profile_updated"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(audits.len(), 2);
    assert!(!format!("{audits:?}").contains("Example"));
    db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
        .update_one(doc! {"_id":&owner}, doc! {"$set":{"erasure_accepted":true}})
        .await
        .unwrap();
    assert!(
        profile::save(
            &db,
            &owner,
            company(),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn profile_lago_payload_tax_invariance_and_clear() {
    use std::sync::Mutex;
    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let writes = seen.clone();
    let router=Router::new()
        .route("/api/v1/customers/owner",get(||async {Json(serde_json::json!({"customer":{"external_id":"owner","billing_entity_code":"sg","taxes":[{"code":"sg_gst_9"}]}}))}))
        .route("/api/v1/billing_entities/sg",get(||async {Json(serde_json::json!({"billing_entity":{"eu_tax_management":false}}))}))
        .route("/api/v1/customers",axum::routing::post(move |Json(body):Json<serde_json::Value>|{let seen=writes.clone();async move {seen.lock().unwrap().push(body);Json(serde_json::json!({"customer":{"external_id":"owner","taxes":[{"code":"sg_gst_9"}]}}))}}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let lago = LagoClient::new(format!("http://{addr}"), "synthetic".into()).unwrap();
    let p = company().validate().unwrap();
    let input = LagoCustomerProfileSync {
        name: "Example Pte Ltd".into(),
        customer_type: p.customer_type,
        legal_name: p.legal_name,
        legal_number: p.registration_number,
        tax_identification_number: p.tax_id,
        address: p.address,
    };
    assert_eq!(
        lago.sync_customer_profile("owner", &input).await.unwrap(),
        LagoProfileSyncOutcome::Synced
    );
    let clear = LagoCustomerProfileSync {
        name: "Owner Display".into(),
        customer_type: BillingCustomerType::Individual,
        legal_name: None,
        legal_number: None,
        tax_identification_number: None,
        address: None,
    };
    assert_eq!(
        lago.sync_customer_profile("owner", &clear).await.unwrap(),
        LagoProfileSyncOutcome::Synced
    );
    let rows = seen.lock().unwrap();
    let b = &rows[1]["customer"];
    for k in [
        "legal_name",
        "legal_number",
        "tax_identification_number",
        "address_line1",
        "address_line2",
        "city",
        "state",
        "zipcode",
        "country",
    ] {
        assert!(b.get(k).unwrap().is_null(), "{k}");
    }
    assert_eq!(b["name"], "Owner Display");
    for k in [
        "tax_codes",
        "currency",
        "timezone",
        "billing_configuration",
        "billing_entity_code",
        "email",
        "firstname",
        "lastname",
        "invoice_custom_section_codes",
    ] {
        assert!(b.get(k).is_none(), "{k}");
    }
    drop(rows);
    server.abort();
}

#[tokio::test]
async fn profile_unsynced_checkout_creates_no_order_and_does_not_consume_key() {
    let db = crate::test_utils::connect_transaction_test_database("b2608gate").await;
    let owner = insert_owner(&db).await;
    let lago = Arc::new(FakeLago {
        profile_safe: Some(false),
        ..Default::default()
    });
    let state = billing_route_state(db.clone(), lago.clone(), 0);
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    profile::save(
        &db,
        &owner,
        company(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let error = state
        .billing
        .create_topup_checkout(&owner, 20, "same-key")
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::BillingProfileSyncPending));
    assert_eq!(
        lago.profile_names.lock().unwrap().len(),
        1,
        "cold refused checkout makes exactly one provider profile attempt"
    );
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.error_code(), 11309);
    assert!(!error.status_code().is_server_error());
    assert_eq!(
        db.collection::<Document>(crate::models::billing_topup_session::COLLECTION_NAME)
            .count_documents(doc! {"owner_id":&owner})
            .await
            .unwrap(),
        0
    );
    // Removing optional details is not required for real users: the fixture now
    // certifies the same version, proving that refusal did not consume the key.
    db.collection::<Document>(crate::models::billing_profile::COLLECTION_NAME).update_one(doc!{"owner_id":&owner},doc!{"$set":{"lago_sync_status":"synced","lago_synced_version":1_i64,"sync_claim_id":bson::Bson::Null,"sync_claim_until":bson::Bson::Null}}).await.unwrap();
    let checkout = state
        .billing
        .create_topup_checkout(&owner, 20, "same-key")
        .await
        .unwrap();
    assert!(!checkout.reused);
    db.collection::<Document>(crate::models::billing_profile::COLLECTION_NAME)
        .update_one(
            doc! {"owner_id":&owner},
            doc! {"$set":{"lago_sync_status":"pending_retry","version":2_i64}},
        )
        .await
        .unwrap();
    let replay = state
        .billing
        .create_topup_checkout(&owner, 20, "same-key")
        .await
        .unwrap();
    assert!(replay.reused);
    assert_eq!(checkout.session.id, replay.session.id);
}

#[tokio::test]
async fn profile_tax_guard_blocks_eu_write_and_detects_postwrite_drift() {
    for eu in [false, true] {
        let writes = Arc::new(AtomicUsize::new(0));
        let count = writes.clone();
        let router=Router::new().route("/api/v1/customers/owner",get(||async {Json(serde_json::json!({"customer":{"external_id":"owner","billing_entity_code":"sg","taxes":[{"code":"sg_gst_9"}]}}))}))
          .route("/api/v1/billing_entities/sg",get(move ||async move {Json(serde_json::json!({"billing_entity":{"eu_tax_management":eu}}))}))
          .route("/api/v1/customers",axum::routing::post(move ||{let count=count.clone();async move {count.fetch_add(1,Ordering::SeqCst);Json(serde_json::json!({"customer":{"external_id":"owner","taxes":[{"code":"changed"}]}}))}}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let lago = LagoClient::new(format!("http://{addr}"), "synthetic".into()).unwrap();
        let input = LagoCustomerProfileSync {
            name: "Owner".into(),
            customer_type: BillingCustomerType::Individual,
            legal_name: None,
            legal_number: None,
            tax_identification_number: None,
            address: None,
        };
        assert_eq!(
            lago.sync_customer_profile("owner", &input).await.unwrap(),
            if eu {
                LagoProfileSyncOutcome::HeldEuAutoTax
            } else {
                LagoProfileSyncOutcome::HeldPostWriteTaxDrift
            }
        );
        assert_eq!(writes.load(Ordering::SeqCst), usize::from(!eu));
        task.abort();
    }
}

#[tokio::test]
async fn profile_pending_payment_webhook_credits_once() {
    let db = crate::test_utils::connect_transaction_test_database("b2608paid").await;
    let owner = insert_owner(&db).await;
    let initial = Arc::new(FakeLago::with_wallet_balance(
        crate::models::credits::Credits::ZERO,
    ));
    let state = billing_route_state(db.clone(), initial, 0);
    state.billing.ensure_wallet(&owner).await.unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    profile::save(
        &db,
        &owner,
        company(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    // ensure_wallet's balance fixture is independent of the provider readback.
    // This explicitly supplies the authoritative paid balance for both replayed
    // webhooks, retaining the exact twenty-credit and single-posting assertions.
    let paid = FakeLago {
        profile_test_provider_balance: Some(20),
        ..Default::default()
    };
    let payload = serde_json::json!({"invoice":{"lago_id":"invoice-paid-2608"},"customer":{"external_id":owner}});
    for _ in 0..2 {
        crate::services::billing::webhook::handle_lago_webhook_event(
            &db,
            Some(&paid),
            "invoice.paid_credit_added",
            &payload,
            900,
        )
        .await
        .unwrap();
    }
    assert_eq!(
        state
            .billing
            .get_wallet(&owner)
            .await
            .unwrap()
            .unwrap()
            .balance_credits,
        crate::models::credits::Credits::from_whole(20)
    );
    assert_eq!(
        db.collection::<Document>(crate::models::billing_ledger::COLLECTION_NAME)
            .count_documents(doc! {"dedupe_key":"lago-invoice:invoice-paid-2608"})
            .await
            .unwrap(),
        1
    );
    assert_ne!(
        profile::get(&db, &owner)
            .await
            .unwrap()
            .unwrap()
            .lago_sync_status,
        BillingProfileSyncStatus::Synced
    );
}

#[tokio::test]
async fn profile_and_pdf_require_org_admin_and_pdf_hides_foreign_invoice() {
    use crate::models::org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgMembership, OrgRole};
    let db = crate::test_utils::connect_transaction_test_database("b2608acl").await;
    let admin = insert_owner(&db).await;
    let member = insert_owner(&db).await;
    let org = insert_owner(&db).await;
    db.collection::<User>(USERS)
        .update_one(doc! {"_id":&org}, doc! {"$set":{"user_type":"org"}})
        .await
        .unwrap();
    for (user, role) in [(&admin, OrgRole::Admin), (&member, OrgRole::Member)] {
        db.collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(&org, user, role, None))
            .await
            .unwrap();
    }
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let query = || {
        Query(ProvisionWalletRequest {
            owner_id: Some(org.clone()),
        })
    };
    assert!(
        billing::get_profile(
            State(state.clone()),
            crate::test_utils::test_auth_user(&admin),
            query()
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        billing::get_profile(
            State(state.clone()),
            crate::test_utils::test_auth_user(&member),
            query()
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        billing::put_profile(
            State(state.clone()),
            crate::test_utils::test_auth_user(&member),
            query(),
            Json(company())
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        billing::invoice_pdf(
            State(state.clone()),
            crate::test_utils::test_auth_user(&member),
            axum::extract::Path("foreign".into()),
            Query(billing::BillQuery {
                owner_id: Some(org),
                ..Default::default()
            })
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        billing::invoice_pdf(
            State(state.clone()),
            crate::test_utils::test_auth_user(&admin),
            axum::extract::Path("foreign".into()),
            Query(billing::BillQuery::default())
        )
        .await,
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
async fn profile_slow_sync_cannot_certify_new_edit_and_retry_restores_owner_name() {
    let db = crate::test_utils::connect_transaction_test_database("b2608cas").await;
    let owner = insert_owner(&db).await;
    let initial = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let wallet = initial.billing.ensure_wallet(&owner).await.unwrap().wallet;
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    profile::save(
        &db,
        &owner,
        company(),
        &actor,
        initial.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let slow = Arc::new(FakeLago {
        profile_safe: Some(true),
        profile_gate: Some((entered.clone(), resume.clone())),
        ..Default::default()
    });
    let db2 = db.clone();
    let owner2 = owner.clone();
    let wallet2 = wallet.clone();
    let slow2 = slow.clone();
    let syncing = tokio::spawn(async move {
        profile::sync(&db2, slow2.as_ref(), None, &owner2, Some(&wallet2))
            .await
            .unwrap()
    });
    entered.notified().await;
    let edited = profile::save(
        &db,
        &owner,
        serde_json::from_value(serde_json::json!({"customer_type":"individual"})).unwrap(),
        &actor,
        initial.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    assert_eq!(edited.version, 2);
    let while_claimed = profile::sync(&db, slow.as_ref(), None, &owner, Some(&wallet))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(while_claimed.lago_synced_version, 0);
    resume.notify_one();
    let old_result = syncing.await.unwrap().unwrap();
    assert_eq!(old_result.version, 2);
    assert_eq!(old_result.lago_synced_version, 0);
    assert_ne!(
        old_result.lago_sync_status,
        BillingProfileSyncStatus::Synced
    );
    let fresh = FakeLago {
        profile_safe: Some(true),
        ..Default::default()
    };
    let p = profile::sync(&db, &fresh, None, &owner, Some(&wallet))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p.version, 2);
    assert_eq!(p.lago_synced_version, 2);
    assert_eq!(p.lago_sync_status, BillingProfileSyncStatus::Synced);
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {"_id":&owner})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fresh.profile_names.lock().unwrap()[0],
        user.display_name.unwrap_or(user.email)
    );
    assert_eq!(slow.profile_names.lock().unwrap()[0], "Example Pte Ltd");
}

#[tokio::test]
async fn profile_pending_warm_charged_admission_performs_no_profile_work() {
    let db = crate::test_utils::connect_transaction_test_database("b2608warm").await;
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;
    let owner = insert_owner(&db).await;
    let lago = Arc::new(FakeLago::default());
    let state = billing_route_state(db.clone(), lago.clone(), 7);
    state.billing.ensure_wallet(&owner).await.unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    profile::save(
        &db,
        &owner,
        company(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let before = bson::to_document(&profile::get(&db, &owner).await.unwrap().unwrap()).unwrap();
    assert_eq!(before.get_str("lago_sync_status").unwrap(), "pending_retry");
    assert_eq!(lago.profile_names.lock().unwrap().len(), 0);
    let ctx = route_context(&COVERAGE_CASES[0], &Uuid::new_v4().to_string(), &owner);
    let metered = state.billing.open(&ctx).await.unwrap();
    assert!(metered.is_enabled());
    assert_eq!(
        lago.profile_names.lock().unwrap().len(),
        0,
        "no Lago profile call (and therefore no downstream Stripe profile call)"
    );
    assert_eq!(
        before,
        bson::to_document(&profile::get(&db, &owner).await.unwrap().unwrap()).unwrap()
    );
    state
        .billing
        .settle(&metered, usage_for(&COVERAGE_CASES[0]).0, None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn profile_tax_hold_release_fences_audit_and_revalidation() {
    let db = crate::test_utils::connect_transaction_test_database("b2608release").await;
    let owner = insert_owner(&db).await;
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    let wallet = state.billing.ensure_wallet(&owner).await.unwrap().wallet;
    profile::save(
        &db,
        &owner,
        company(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let rows = db.collection::<Document>(crate::models::billing_profile::COLLECTION_NAME);
    let hold = || doc! {"$set":{"lago_sync_status":"held_tax_guard","lago_sync_error":"post_write_tax_drift","lago_synced_version":1_i64,"sync_claim_id":"active","sync_claim_until":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::seconds(120))}};
    rows.update_one(doc! {"owner_id":&owner}, hold())
        .await
        .unwrap();
    let release = || profile::ReleaseTaxGuard {
        reason: "Verified current customer taxes in Lago".into(),
    };
    assert!(matches!(
        profile::release_tax_guard(
            &db,
            &owner,
            release(),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    rows.update_one(doc!{"owner_id":&owner},doc!{"$set":{"sync_claim_until":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
    profile::release_tax_guard(
        &db,
        &owner,
        release(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let released = profile::get(&db, &owner).await.unwrap().unwrap();
    assert_eq!(released.version, 1);
    assert_eq!(released.lago_synced_version, 1);
    assert_eq!(
        released.lago_sync_status,
        BillingProfileSyncStatus::PendingRetry
    );
    assert!(matches!(
        profile::release_tax_guard(
            &db,
            &owner,
            release(),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let events: Vec<Document> = db
        .collection::<Document>(AUDIT_LOG)
        .find(doc! {"event_type":"billing_profile_tax_guard_released"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert!(format!("{events:?}").contains("post_write_tax_drift"));
    assert!(!format!("{events:?}").contains("Example Pte Ltd"));
    let safe = FakeLago {
        profile_safe: Some(true),
        ..Default::default()
    };
    let synced = profile::sync(&db, &safe, None, &owner, Some(&wallet))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(synced.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert_eq!(
        safe.profile_names.lock().unwrap().len(),
        1,
        "matching old counters must still revalidate after release"
    );
    rows.update_one(
        doc! {"owner_id":&owner},
        doc! {"$set":{"lago_sync_status":"held_tax_guard","lago_sync_error":"eu_auto_tax"}},
    )
    .await
    .unwrap();
    profile::release_tax_guard(
        &db,
        &owner,
        release(),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let unsafe_lago = FakeLago {
        profile_safe: Some(false),
        ..Default::default()
    };
    let held = profile::sync(&db, &unsafe_lago, None, &owner, Some(&wallet))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        held.lago_sync_status,
        BillingProfileSyncStatus::HeldTaxGuard
    );
    assert_eq!(held.lago_sync_error.as_deref(), Some("eu_auto_tax"));
    assert_eq!(held.version, 1);
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    // Non-admin and non-first-party identities fail before the release service.
    use axum::extract::Path;
    let auth = crate::test_utils::test_auth_user(&owner);
    assert!(matches!(
        crate::handlers::admin_billing::release_profile_tax_guard(
            State(state.clone()),
            auth.clone(),
            Path(owner.clone()),
            Json(release())
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
    let mut nonfirst = auth;
    nonfirst.auth_method = crate::mw::auth::AuthMethod::ApiKey;
    assert!(
        crate::handlers::admin_billing::release_profile_tax_guard(
            State(state.clone()),
            nonfirst,
            Path(owner.clone()),
            Json(release())
        )
        .await
        .is_err()
    );
    let admin = crate::services::role_service::get_platform_role_ids(&db)
        .await
        .unwrap()
        .admin;
    db.collection::<Document>(USERS)
        .update_one(doc! {"_id":&owner}, doc! {"$set":{"role_ids":[admin]}})
        .await
        .unwrap();
    for method in [
        crate::mw::auth::AuthMethod::ApiKey,
        crate::mw::auth::AuthMethod::AccessToken,
    ] {
        let mut admin_identity = crate::test_utils::test_auth_user(&owner);
        admin_identity.auth_method = method.clone();
        if method == crate::mw::auth::AuthMethod::AccessToken {
            admin_identity.oauth_client_id = Some("synthetic-third-party-client".into());
        }
        let denied = crate::handlers::admin_billing::release_profile_tax_guard(
            State(state.clone()),
            admin_identity,
            Path(owner.clone()),
            Json(release()),
        )
        .await
        .unwrap_err();
        assert_eq!(
            denied.status_code(),
            StatusCode::FORBIDDEN,
            "an admin still requires first-party human authority"
        );
    }
    assert_eq!(
        crate::handlers::admin_billing::release_profile_tax_guard(
            State(state.clone()),
            crate::test_utils::test_auth_user(&owner),
            Path(owner.clone()),
            Json(release())
        )
        .await
        .unwrap(),
        StatusCode::NO_CONTENT
    );
    // Restore the hold to verify erasure/deletion fences without provider writes.
    rows.update_one(
        doc! {"owner_id":&owner},
        doc! {"$set":{"lago_sync_status":"held_tax_guard","lago_sync_error":"eu_auto_tax"}},
    )
    .await
    .unwrap();
    db.collection::<Document>(USERS)
        .update_one(
            doc! {"_id":&owner},
            doc! {"$set":{"credit_funding_deleting":true}},
        )
        .await
        .unwrap();
    assert!(matches!(
        profile::release_tax_guard(
            &db,
            &owner,
            release(),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await,
        Err(AppError::NotFound(_))
    ));
    db.collection::<Document>(USERS)
        .update_one(
            doc! {"_id":&owner},
            doc! {"$unset":{"credit_funding_deleting":""}},
        )
        .await
        .unwrap();
    db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
        .update_one(doc! {"_id":&owner}, doc! {"$set":{"erasure_accepted":true}})
        .await
        .unwrap();
    assert!(
        profile::release_tax_guard(
            &db,
            &owner,
            release(),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await
        .is_err()
    );
    assert_eq!(
        profile::get(&db, &owner)
            .await
            .unwrap()
            .unwrap()
            .lago_sync_status,
        BillingProfileSyncStatus::HeldTaxGuard
    );
}

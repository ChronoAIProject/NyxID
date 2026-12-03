use super::*;
use crate::models::billing_wallet_setup::{BillingWalletSetup, COLLECTION_NAME as SETUPS};
use crate::services::{
    auth_service,
    billing::wallet_setup,
    feature_flag_service as flags,
    social_auth_service::{self, SocialProfile, SocialProvider},
};

#[tokio::test]
async fn wallet_setup_seventy_five_disabled_rows_do_not_spend_the_provider_attempt_batch() {
    let db = connect_test_database("wallet_setup_fairness")
        .await
        .unwrap();
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::Global,
        false,
        "test",
    )
    .await
    .unwrap();
    let mut disabled = Vec::new();
    for n in 0..75 {
        let owner = format!("{n:08}-0000-4000-8000-000000000000");
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let now = Utc::now();
        db.collection::<BillingWalletSetup>(SETUPS)
            .insert_one(BillingWalletSetup {
                id: Uuid::new_v4().to_string(),
                owner_id: owner.clone(),
                attempts: 0,
                failure: None,
                next_attempt_at: now - Duration::hours(1),
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        disabled.push(owner);
    }
    let receipt = doc! {"_id":format!("billing:provision:{}",disabled[0]),"record_kind":"checkpoint","checkpoint":{"wallet_dispatch_started":true,"fixture":"preserve"}};
    db.collection::<Document>(crate::models::coordination::LEASE_COLLECTION_NAME)
        .insert_one(&receipt)
        .await
        .unwrap();
    let fresh = auth_service::register_user(
        &db,
        "fresh-fairness@example.test",
        "test-password-3222",
        None,
        None,
        true,
    )
    .await
    .unwrap();
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::User(fresh.user_id.clone()),
        true,
        "test",
    )
    .await
    .unwrap();
    wallet_setup::after_human_login(&db, &disabled[0]).await;
    assert!(
        db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
            .find_one(doc! {"_id":&disabled[0]})
            .await
            .unwrap()
            .is_none()
    );
    let lago = Arc::new(FakeLago::default());
    let state = billing_route_state(db.clone(), lago.clone(), 0);
    // ONE real pass must reach the fresh eligible signup after 75 older disabled rows.
    wallet_setup::run_once(&db, &state.billing).await.unwrap();
    assert!(
        state
            .billing
            .get_wallet(&fresh.user_id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.collection::<Document>(SETUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<Document>(crate::models::coordination::LEASE_COLLECTION_NAME)
            .find_one(doc! {"_id":receipt.get_str("_id").unwrap()})
            .await
            .unwrap(),
        Some(receipt)
    );
    wallet_setup::after_human_login(&db, &disabled[0]).await;
    assert_eq!(
        db.collection::<Document>(SETUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::User(disabled[1].clone()),
        true,
        "test",
    )
    .await
    .unwrap();
    wallet_setup::run_once(&db, &state.billing).await.unwrap();
    assert!(
        state
            .billing
            .get_wallet(&disabled[1])
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn wallet_setup_queued_discovery_and_login_preserve_owner_fence_and_backoff() {
    let db = connect_test_database("wallet_setup_no_churn")
        .await
        .unwrap();
    let fresh = auth_service::register_user(
        &db,
        "queued@example.test",
        "test-password-3222",
        None,
        None,
        true,
    )
    .await
    .unwrap();
    db.collection::<Document>(SETUPS).update_one(doc! {"owner_id":&fresh.user_id},doc! {"$set":{"next_attempt_at":bson::DateTime::from_chrono(Utc::now()+Duration::hours(1))}}).await.unwrap();
    let fences = db.collection::<Document>(crate::services::erasure_admission::COLLECTION);
    let before = fences.find_one(doc! {"_id":&fresh.user_id}).await.unwrap();
    let queued = db
        .collection::<Document>(SETUPS)
        .find_one(doc! {"owner_id":&fresh.user_id})
        .await
        .unwrap();
    wallet_setup::after_human_login(&db, &fresh.user_id).await;
    let lago = Arc::new(FakeLago::default());
    let state = billing_route_state(db.clone(), lago.clone(), 0);
    wallet_setup::run_once(&db, &state.billing).await.unwrap();
    assert_eq!(
        fences.find_one(doc! {"_id":&fresh.user_id}).await.unwrap(),
        before
    );
    assert_eq!(
        db.collection::<Document>(SETUPS)
            .find_one(doc! {"owner_id":&fresh.user_id})
            .await
            .unwrap(),
        queued
    );
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 0);
}

async fn wallet_setup_stops_at_owner_boundary(lose_lease: bool) {
    let db = connect_test_database("wallet_setup_boundary")
        .await
        .unwrap();
    insert_owner(&db).await;
    insert_owner(&db).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let lago = Arc::new(FakeLago {
        wallet_gate: Some((entered.clone(), resume.clone())),
        ..FakeLago::default()
    });
    let state = billing_route_state(db.clone(), lago.clone(), 0);
    let shutdown = crate::services::shutdown::Runtime::default();
    let run_db = db.clone();
    let billing = state.billing.clone();
    let run_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        Box::pin(wallet_setup::run_once_with_shutdown(
            &run_db,
            &billing,
            &run_shutdown,
        ))
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    if lose_lease {
        db.collection::<Document>(crate::models::coordination::LEASE_COLLECTION_NAME)
            .update_one(
                doc! {"_id":"billing:personal-wallet-setup"},
                doc! {"$set":{"lease_id":"successor"}},
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    } else {
        shutdown.begin_drain();
    }
    resume.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.collection::<Document>(BILLING_WALLET)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(SETUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    if lose_lease {
        assert_eq!(
            db.collection::<Document>(crate::models::coordination::LEASE_COLLECTION_NAME)
                .find_one(doc! {"_id":"billing:personal-wallet-setup"})
                .await
                .unwrap()
                .unwrap()
                .get_str("lease_id"),
            Ok("successor")
        );
    }
}

#[tokio::test]
async fn wallet_setup_lease_loss_finishes_current_owner_without_claiming_another() {
    wallet_setup_stops_at_owner_boundary(true).await;
}

#[tokio::test]
async fn wallet_setup_shutdown_finishes_current_owner_without_claiming_another() {
    wallet_setup_stops_at_owner_boundary(false).await;
}
use mongodb::bson::Document;

#[tokio::test]
async fn wallet_setup_provider_outage_persists_safe_retry_and_recovers_without_login_or_reads() {
    let db = connect_test_database("wallet_setup_retry").await.unwrap();
    let owner = insert_owner(&db).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let failed = BillingService::new_with_lago(
        db.clone(),
        Arc::new(test_app_config()),
        Arc::new(
            crate::services::billing::lago_client::LagoClient::new(
                unavailable,
                "fixture-secret-not-for-output".into(),
            )
            .unwrap(),
        ),
    );
    let mut config = test_app_config();
    config.billing_enabled = true;
    let failed =
        BillingService::new_with_lago(db.clone(), Arc::new(config), failed.lago_client().unwrap());
    wallet_setup::run_once(&db, &failed).await.unwrap();
    let row = db
        .collection::<BillingWalletSetup>(SETUPS)
        .find_one(doc! {"owner_id":&owner})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.attempts, 1);
    assert_eq!(
        row.failure,
        Some(crate::models::billing_wallet_setup::SetupFailure::ProviderUnavailable)
    );
    assert!(row.next_attempt_at > row.updated_at);
    let observed = wallet_setup::readiness(&db, &failed, &owner).await.unwrap();
    assert_eq!(observed.status, "failed");
    assert!(observed.wallet.is_none());
    let healthy = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    db.collection::<Document>(SETUPS)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    wallet_setup::run_once(&db, &healthy.billing).await.unwrap();
    assert!(healthy.billing.get_wallet(&owner).await.unwrap().is_some());
    assert_eq!(
        db.collection::<Document>(SETUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn wallet_setup_signup_obligation_failure_aborts_user_insert() {
    let db = connect_test_database("wallet_setup_atomic").await.unwrap();
    db.run_command(doc! {"create":SETUPS,"validator":{"owner_id":{"$eq":"impossible"}}})
        .await
        .unwrap();
    let result = auth_service::register_user(
        &db,
        "rollback@example.test",
        "test-password-3222",
        None,
        None,
        true,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        db.collection::<Document>(USERS)
            .count_documents(doc! {"email":"rollback@example.test"})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn wallet_setup_invited_social_signup_commits_redemption_and_obligation_together() {
    let db = connect_test_database("wallet_setup_invited").await.unwrap();
    let code =
        crate::services::invite_code_service::create_invite_code(&db, "fixture-admin", 1, None)
            .await
            .unwrap();
    let reservation = crate::services::invite_code_service::reserve_invite_code(
        &db,
        &code.code,
        "invited@example.test",
    )
    .await
    .unwrap();
    let social = social_auth_service::find_or_create_user_with_invite(
        &db,
        &SocialProfile {
            provider: SocialProvider::Google,
            provider_id: "invited-social".into(),
            email: "invited@example.test".into(),
            display_name: None,
            avatar_url: None,
        },
        true,
        Some(&reservation),
    )
    .await
    .unwrap();
    assert!(
        db.collection::<BillingWalletSetup>(SETUPS)
            .find_one(doc! {"owner_id":&social.user.id})
            .await
            .unwrap()
            .is_some()
    );
    let invite = db
        .collection::<Document>(crate::models::invite_code::COLLECTION_NAME)
        .find_one(doc! {"_id":code.id})
        .await
        .unwrap()
        .unwrap();
    let usages = invite.get_array("usages").unwrap();
    assert_eq!(usages.len(), 1);
    assert_eq!(
        usages[0].as_document().unwrap().get_str("user_id"),
        Ok(social.user.id.as_str())
    );
    assert!(
        db.collection::<BillingWallet>(BILLING_WALLET)
            .find_one(doc! {"owner_id":social.user.id})
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn wallet_setup_discovery_cursor_survives_restart_and_reaches_later_eligible_people() {
    let db = connect_test_database("wallet_setup_cursor").await.unwrap();
    let people: Vec<_> = (0..101)
        .map(|n| {
            test_user(
                &format!("{n:08}-0000-4000-8000-000000000000"),
                UserType::Person,
            )
        })
        .collect();
    let last = people.last().unwrap().id.clone();
    db.collection::<User>(USERS)
        .insert_many(people)
        .await
        .unwrap();
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::Global,
        false,
        "test",
    )
    .await
    .unwrap();
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::User(last.clone()),
        true,
        "test",
    )
    .await
    .unwrap();
    let lago = Arc::new(FakeLago::default());
    let first = billing_route_state(db.clone(), lago.clone(), 0);
    wallet_setup::run_once(&db, &first.billing).await.unwrap();
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 0);
    let next = billing_route_state(db.clone(), lago.clone(), 0);
    wallet_setup::run_once(&db, &next.billing).await.unwrap();
    assert!(next.billing.get_wallet(&last).await.unwrap().is_some());
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn wallet_setup_email_social_and_older_account_converge_without_client_provisioning() {
    let db = connect_test_database("wallet_lifecycle").await.unwrap();
    let email = auth_service::register_user(
        &db,
        "wallet-email@example.test",
        "test-password-3222",
        None,
        None,
        true,
    )
    .await
    .unwrap();
    let social = social_auth_service::find_or_create_user(
        &db,
        &SocialProfile {
            provider: SocialProvider::Google,
            provider_id: "social-3222".into(),
            email: "wallet-social@example.test".into(),
            display_name: Some("Social wallet".into()),
            avatar_url: None,
        },
        true,
    )
    .await
    .unwrap();
    assert!(social.was_newly_created);
    for owner in [&email.user_id, &social.user.id] {
        assert!(
            db.collection::<BillingWalletSetup>(SETUPS)
                .find_one(doc! {"owner_id":owner})
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.collection::<BillingWallet>(BILLING_WALLET)
                .find_one(doc! {"owner_id":owner})
                .await
                .unwrap()
                .is_none()
        );
    }
    let older = insert_owner(&db).await;
    let lago = Arc::new(FakeLago {
        wallet_balance: Some(crate::models::credits::Credits::ZERO),
        ..FakeLago::default()
    });
    let state = billing_route_state(db.clone(), lago.clone(), 0);
    let (a, b) = tokio::join!(
        wallet_setup::run_once(&db, &state.billing),
        wallet_setup::run_once(&db, &state.billing)
    );
    a.unwrap();
    b.unwrap();
    for owner in [&email.user_id, &social.user.id, &older] {
        let result = wallet_setup::readiness(&db, &state.billing, owner)
            .await
            .unwrap();
        assert_eq!(result.status, "ready");
        assert_eq!(
            result.wallet.unwrap().balance_credits,
            crate::models::credits::Credits::ZERO
        );
    }
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 3);
    assert_eq!(
        db.collection::<Document>(SETUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(lago.topup_wallets.lock().unwrap().is_empty());
    wallet_setup::run_once(&db, &state.billing).await.unwrap();
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn wallet_setup_disabled_rollout_and_inactive_org_erased_owners_never_create() {
    let db = connect_test_database("wallet_lifecycle_gates")
        .await
        .unwrap();
    let owner = insert_owner(&db).await;
    let inactive = insert_owner(&db).await;
    let org = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    db.collection::<Document>(USERS)
        .update_one(doc! {"_id":&inactive}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let erased = insert_owner(&db).await;
    db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
        .insert_one(doc! {"_id":&erased,"erasure_accepted":true})
        .await
        .unwrap();
    let lago = Arc::new(FakeLago::default());
    let state = billing_route_state(db.clone(), lago.clone(), 0);
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::Global,
        false,
        "test",
    )
    .await
    .unwrap();
    wallet_setup::run_once(&db, &state.billing).await.unwrap();
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 0);
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        "test",
    )
    .await
    .unwrap();
    wallet_setup::after_human_login(&db, &owner).await;
    // Simulated restart: new service instance, same durable DB/obligation.
    let restarted = billing_route_state(db.clone(), lago.clone(), 0);
    wallet_setup::run_once(&db, &restarted.billing)
        .await
        .unwrap();
    assert_eq!(lago.wallet_creates.load(Ordering::SeqCst), 1);
    for other in [&inactive, &org, &erased] {
        assert!(restarted.billing.get_wallet(other).await.unwrap().is_none());
    }
}

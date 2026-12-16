use super::*;
use crate::{
    models::user::UserType,
    services::{auth_service, registration_email},
    test_utils::{connect_test_database, test_user},
};
use lettre::{AsyncSmtpTransport, Message, Tokio1Executor};
use mongodb::bson::{DateTime, Document};
use tokio::{io::AsyncWriteExt, net::TcpListener};

fn password_user() -> User {
    let mut user = test_user(&uuid::Uuid::new_v4().to_string(), UserType::Person);
    user.email_verified = false;
    user.password_hash = Some(generate_random_token());
    user
}

#[tokio::test]
async fn resend_recovers_failed_delivery_and_expired_links() {
    let db = connect_test_database("email_resend_recovery")
        .await
        .unwrap();
    for expired in [false, true] {
        let mut user = password_user();
        let original = Zeroizing::new(generate_random_token());
        user.email_verification_token = Some(hash_token(&original));
        user.email_verification_expires_at =
            Some(Utc::now() + chrono::Duration::hours(if expired { -1 } else { 24 }));
        db.collection::<User>(USERS)
            .insert_one(&user)
            .await
            .unwrap();
        if expired {
            assert!(
                auth_service::verify_email(&db, &original, None)
                    .await
                    .is_err()
            );
        } else {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket
                    .write_all(b"421 Service unavailable\r\n")
                    .await
                    .unwrap();
            });
            let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
                .port(port)
                .build();
            let message = Message::builder()
                .from("sender@example.test".parse().unwrap())
                .to(user.email.parse().unwrap())
                .body(original.to_string())
                .unwrap();
            assert!(!registration_email::deliver(&transport, message).await);
            server.await.unwrap();
        }
        let token = prepare_resend(
            &db,
            &format!(" {} ", user.email.to_uppercase()),
            "127.0.0.1",
            true,
        )
        .await
        .unwrap()
        .expect("eligible account");
        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! {"_id": &user.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.email_verification_token.as_deref(),
            Some(hash_token(&token).as_str())
        );
        let remaining = stored.email_verification_expires_at.unwrap() - Utc::now();
        assert!(remaining > chrono::Duration::hours(23));
        assert!(remaining <= chrono::Duration::hours(24));
        assert!(
            auth_service::verify_email(&db, &original, None)
                .await
                .is_err()
        );
        assert_eq!(
            auth_service::verify_email(&db, &token, None).await.unwrap(),
            user.id
        );
        assert!(auth_service::verify_email(&db, &token, None).await.is_err());
    }
}

#[tokio::test]
async fn resend_skips_ineligible_accounts_without_changing_them() {
    let db = connect_test_database("email_resend_eligibility")
        .await
        .unwrap();
    for kind in [
        "verified",
        "inactive",
        "passwordless",
        "org",
        "deleting",
        "disabled",
    ] {
        let mut user = password_user();
        match kind {
            "verified" => user.email_verified = true,
            "inactive" => user.is_active = false,
            "passwordless" => user.password_hash = None,
            "org" => user.user_type = UserType::Org,
            _ => {}
        }
        db.collection::<User>(USERS)
            .insert_one(&user)
            .await
            .unwrap();
        if kind == "deleting" {
            db.collection::<Document>(USERS)
                .update_one(
                    doc! {"_id": &user.id},
                    doc! {"$set": {"platform_personal_deleting": true}},
                )
                .await
                .unwrap();
        }
        assert!(
            prepare_resend(&db, &user.email, kind, kind != "disabled")
                .await
                .unwrap()
                .is_none()
        );
        let row = db
            .collection::<User>(USERS)
            .find_one(doc! {"_id": &user.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.email_verification_token, user.email_verification_token);
    }
    assert!(
        prepare_resend(&db, "absent@example.test", "unknown", true)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn resend_budgets_do_not_depend_on_account_existence() {
    use crate::models::coordination::RATE_WINDOW_COLLECTION_NAME;
    let db = connect_test_database("email_resend_limits").await.unwrap();
    let user = password_user();
    db.collection::<User>(USERS)
        .insert_one(&user)
        .await
        .unwrap();
    for email in [&user.email, &"absent@example.test".to_string()] {
        prepare_resend(&db, email, email, true).await.unwrap();
        assert!(matches!(
            prepare_resend(&db, &email.to_uppercase(), email, true).await,
            Err(AppError::RateLimitedWithRetry { .. })
        ));
        for _ in 0..4 {
            db.collection::<Document>(RATE_WINDOW_COLLECTION_NAME)
                .delete_many(doc! {"namespace": "verification_resend_email_minute"})
                .await
                .unwrap();
            prepare_resend(&db, email, &uuid::Uuid::new_v4().to_string(), true)
                .await
                .unwrap();
        }
        db.collection::<Document>(RATE_WINDOW_COLLECTION_NAME)
            .delete_many(doc! {"namespace": "verification_resend_email_minute"})
            .await
            .unwrap();
        assert!(matches!(
            prepare_resend(&db, email, "another-ip", true).await,
            Err(AppError::RateLimitedWithRetry { .. })
        ));
    }
    for i in 0..5 {
        prepare_resend(&db, &format!("unknown-{i}@example.test"), "shared-ip", true)
            .await
            .unwrap();
    }
    assert!(matches!(
        prepare_resend(&db, "other@example.test", "shared-ip", true).await,
        Err(AppError::RateLimitedWithRetry { .. })
    ));
    let rows = db.collection::<Document>(RATE_WINDOW_COLLECTION_NAME);
    assert_eq!(
        rows.count_documents(doc! {"key_hash": &user.email})
            .await
            .unwrap(),
        0
    );
    // Keep the clock bound observable without sleeping across a rate window.
    assert!(
        rows.count_documents(doc! {"expires_at": {"$gt": DateTime::now()}})
            .await
            .unwrap()
            > 0
    );
}

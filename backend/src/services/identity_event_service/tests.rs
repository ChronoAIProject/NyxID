use super::*;
use crate::{
    models::{
        oauth_client::ScopeProvenance,
        org_membership::{self, OrgRole},
        user::{self, UserType},
    },
    services::{
        admin_user_service, consent_service, key_service, oauth_client_service, org_service,
        token_service,
    },
    test_utils::{
        connect_transaction_test_database, test_app_state, test_encryption_keys, test_membership,
        test_user,
    },
};
use serde_json::{Value, json};

async fn fixture(prefix: &str) -> (Database, String, String) {
    let db = connect_transaction_test_database(prefix).await;
    ensure_indexes(&db).await.unwrap();
    let user = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_user(&user, UserType::Person))
        .await
        .unwrap();
    let (client, _) = oauth_client_service::create_client(
        &db,
        "Receiver",
        &["https://example.test/cb".into()],
        "confidential",
        &user,
        "",
        "openid",
        ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    (db, user, client.id)
}

async fn enable(db: &Database, client: &str, url: &str, secret: &str) {
    let row = oauth_client_service::get_client(db, client).await.unwrap();
    let keys = test_encryption_keys();
    let bytes = secrets::encrypt(
        &keys,
        client,
        row.created_by.as_deref().unwrap(),
        secrets::IDENTITY,
        secret,
    )
    .await
    .unwrap();
    let mut set = doc! {"identity_event_url":url,"identity_event_generation":Uuid::new_v4().to_string(),"identity_event_jwks":"initial",
    "identity_event_secret_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes}};
    let mut unset = doc! {};
    crate::services::credential_record_service::mark_classic_update(
        &mut set,
        &mut unset,
        &keys,
        secrets::IDENTITY,
    );
    db.collection::<Document>(CLIENTS)
        .update_one(doc! {"_id":client}, doc! {"$set":set,"$unset":unset})
        .await
        .unwrap();
}

async fn events(db: &Database) -> Vec<Value> {
    db.collection::<Document>(COLLECTION_NAME)
        .find(doc! {})
        .await
        .unwrap()
        .map_ok(|row| serde_json::from_str(row.get_str("body").unwrap()).unwrap())
        .try_collect()
        .await
        .unwrap()
}

#[tokio::test]
async fn identity_events_follow_transaction_and_signing_set() {
    let (db, user, client) = fixture("identity_tx").await;
    let change = || Event::Disabled { user_id: &user };
    let mut tx = db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    emit(&db, &mut tx, change()).await.unwrap();
    tx.commit_transaction().await.unwrap();
    assert!(events(&db).await.is_empty());
    enable(
        &db,
        &client,
        "https://example.test/events",
        &crate::crypto::token::generate_random_token(),
    )
    .await;
    tx.start_transaction().await.unwrap();
    db.collection::<Document>(user::COLLECTION_NAME)
        .update_one(doc! {"_id":&user}, doc! {"$set":{"is_active":false}})
        .session(&mut tx)
        .await
        .unwrap();
    emit(&db, &mut tx, change()).await.unwrap();
    assert_eq!(
        db.collection::<Document>(COLLECTION_NAME)
            .count_documents(doc! {})
            .session(&mut tx)
            .await
            .unwrap(),
        1
    );
    tx.abort_transaction().await.unwrap();
    assert!(events(&db).await.is_empty());
    observe_keys(&db, "initial").await.unwrap();
    observe_keys(&db, "changed").await.unwrap();
    observe_keys(&db, "changed").await.unwrap();
    let pending = events(&db).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["event_type"], "signing_keys.changed");
    assert_eq!(pending[0]["data"], json!({}));
    let row = claim(&db).await.unwrap().unwrap();
    enable(
        &db,
        &client,
        "https://other.test/events",
        &crate::crypto::token::generate_random_token(),
    )
    .await;
    dispatch(&db, &test_encryption_keys(), row).await.unwrap();
    let stats = diagnostics(&db).await.unwrap();
    assert_eq!((stats.failed, stats.oldest_pending_age_seconds), (1, None));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn identity_source_mutations_use_predecessor_and_subject_ids() {
    let (db, user, client) = fixture("identity_changes").await;
    enable(
        &db,
        &client,
        "https://example.test/events",
        &crate::crypto::token::generate_random_token(),
    )
    .await;
    let state = test_app_state(db.clone());
    let issued = token_service::create_session_and_issue_tokens(
        &db,
        &state.config,
        &state.jwt_keys,
        &user,
        None,
        None,
    )
    .await
    .unwrap();
    token_service::revoke_session(
        &db,
        &issued.session_id,
        token_service::RevocationReason::Logout,
        None,
    )
    .await
    .unwrap();
    consent_service::grant_consent(&db, &user, &client, "openid")
        .await
        .unwrap();
    consent_service::revoke_consent(&db, &user, &client)
        .await
        .unwrap();
    let key = key_service::create_api_key(
        &db, &user, "example", "read", None, None, None, None, None, None, None, None, None, None,
        None,
    )
    .await
    .unwrap();
    let rotated = key_service::rotate_api_key(&db, &state.encryption_keys, &user, &key.id)
        .await
        .unwrap();
    let (_, _, hash) = key_service::generate_scoped_api_key();
    crate::services::api_key_mutation_service::update_one(
        &db,
        doc! {"_id": &rotated.id},
        doc! {"$set": {"key_hash": hash}},
        None,
    )
    .await
    .unwrap();
    key_service::delete_api_key(&db, &user, &rotated.id)
        .await
        .unwrap();
    let org = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    let member = test_membership(&org, &user, OrgRole::Viewer, None);
    db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
        .insert_one(&member)
        .await
        .unwrap();
    org_service::update_membership(&db, &member.id, Some(OrgRole::Member), None, None)
        .await
        .unwrap();
    org_service::revoke_membership(&db, &org, &user)
        .await
        .unwrap();
    admin_user_service::revoke_all_user_sessions(&db, &user)
        .await
        .unwrap();
    admin_user_service::set_user_active(&db, &Uuid::new_v4().to_string(), &user, false)
        .await
        .unwrap();
    let actual = events(&db).await;
    for (kind, data) in [
        (
            "session.revoked",
            json!({"user_id":user,"session_id":issued.session_id}),
        ),
        ("user.tokens_revoked", json!({"user_id":user})),
        ("user.disabled", json!({"user_id":user})),
        (
            "oauth_consent.revoked",
            json!({"user_id":user,"client_id":client}),
        ),
        ("agent_key.rotated", json!({"user_id":user,"key_id":key.id})),
        (
            "agent_key.rotated",
            json!({"user_id":user,"key_id":rotated.id}),
        ),
        (
            "agent_key.revoked",
            json!({"user_id":user,"key_id":rotated.id}),
        ),
        (
            "organization_member.role_changed",
            json!({"user_id":user,"organization_id":org}),
        ),
        (
            "organization_member.removed",
            json!({"user_id":user,"organization_id":org}),
        ),
    ] {
        assert!(
            actual
                .iter()
                .any(|event| event["event_type"] == kind && event["data"] == data),
            "missing {kind}"
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn identity_org_deletion_and_erasure_invalidate_members_and_grants() {
    use crate::services::{audit_service::AuditActor, personal_erasure_service};
    let (db, admin, client) = fixture("identity_erasure").await;
    crate::test_utils::init_test_audit_chain_hmac_key();
    personal_erasure_service::ensure_indexes(&db).await.unwrap();
    enable(
        &db,
        &client,
        "https://example.test/events",
        &crate::crypto::token::generate_random_token(),
    )
    .await;
    let subject = Uuid::new_v4().to_string();
    let deleted = Uuid::new_v4().to_string();
    let retained = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_many([
            test_user(&subject, UserType::Person),
            test_user(&deleted, UserType::Org),
            test_user(&retained, UserType::Org),
        ])
        .await
        .unwrap();
    db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
        .insert_many([
            test_membership(&deleted, &admin, OrgRole::Admin, None),
            test_membership(&deleted, &subject, OrgRole::Member, None),
            test_membership(&retained, &subject, OrgRole::Viewer, None),
        ])
        .await
        .unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&admin));
    Box::pin(org_service::delete_org_user(&db, &deleted, &actor))
        .await
        .unwrap();
    let key = key_service::create_api_key(
        &db, &subject, "example", "read", None, None, None, None, None, None, None, None, None,
        None, None,
    )
    .await
    .unwrap();
    consent_service::grant_consent(&db, &subject, &client, "openid")
        .await
        .unwrap();
    Box::pin(personal_erasure_service::accept(
        &db, &subject, &subject, None,
    ))
    .await
    .unwrap();
    let actual = events(&db).await;
    for (kind, data) in [
        ("organization.deleted", json!({"organization_id":deleted})),
        (
            "organization_member.removed",
            json!({"organization_id":deleted,"user_id":subject}),
        ),
        (
            "organization_member.removed",
            json!({"organization_id":deleted,"user_id":admin}),
        ),
        (
            "organization_member.removed",
            json!({"organization_id":retained,"user_id":subject}),
        ),
        ("user.disabled", json!({"user_id":subject})),
        ("user.tokens_revoked", json!({"user_id":subject})),
        (
            "agent_key.revoked",
            json!({"user_id":subject,"key_id":key.id}),
        ),
        (
            "oauth_consent.revoked",
            json!({"user_id":subject,"client_id":client}),
        ),
    ] {
        assert_eq!(
            actual
                .iter()
                .filter(|event| event["event_type"] == kind && event["data"] == data)
                .count(),
            1,
            "{kind}"
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn identity_timeout_retries_exact_bytes_and_only_one_replica_claims() {
    retry_delivery(false).await;
}

#[tokio::test]
async fn standing_delivery_retries_the_same_signed_hint_to_one_receiver() {
    retry_delivery(true).await;
}

async fn retry_delivery(standing: bool) {
    use axum::{
        Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    let (db, user, client) = fixture("identity_send").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let _fixture = crate::services::resource_adapter::register_test_origin(&origin);
    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let app = Router::new().route(
        "/hook",
        post(move |headers: HeaderMap, body: String| {
            let sender = sender.clone();
            let first = first.clone();
            async move {
                sender.send((headers, body)).unwrap();
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
                StatusCode::NO_CONTENT
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let secret = crate::crypto::token::generate_random_token();
    enable(&db, &client, &format!("{origin}/hook"), &secret).await;
    let mut tx = db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    if standing {
        let service = Uuid::new_v4().to_string();
        db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME)
            .insert_one(doc! {"_id":&service,"standing_receiver_client_id":&client})
            .await
            .unwrap();
        db.collection::<Document>(CLIENTS)
            .insert_one(doc!{"_id":Uuid::new_v4().to_string(),"is_active":true,"identity_event_generation":"other"}).await.unwrap();
        standing_changed(&db, &mut tx, &client, &service, &user, 1, None)
            .await
            .unwrap();
    } else {
        emit(&db, &mut tx, Event::Disabled { user_id: &user })
            .await
            .unwrap();
    }
    tx.commit_transaction().await.unwrap();
    let keys = test_encryption_keys();
    // A worker stalled until lease loss cannot send or settle its successor.
    let stalled = claim(&db).await.unwrap().unwrap();
    assert_eq!(stalled.client_id, client);
    db.collection::<Document>(COLLECTION_NAME)
        .update_one(doc! {}, doc! {"$set":{"due_at":bson::DateTime::now()}})
        .await
        .unwrap();
    let mut stalled = Some(stalled);
    let mut original = None;
    for attempt in 0..2 {
        let (a, b) = tokio::join!(claim(&db), claim(&db));
        let row = a.unwrap().xor(b.unwrap()).expect("one lease");
        if let Some(expired) = stalled.take() {
            dispatch(&db, &keys, expired).await.unwrap();
            assert!(received.try_recv().is_err());
        }
        let id = row.id.clone();
        dispatch(&db, &keys, row).await.unwrap();
        let (headers, body) = received.try_recv().unwrap();
        assert_eq!(headers["x-nyxid-delivery-id"], id);
        let timestamp = headers["x-nyxid-timestamp"].to_str().unwrap();
        assert_eq!(
            headers["x-nyxid-signature"],
            format!(
                "sha256={}",
                webhook::compute_timestamped_signature(
                    secret.as_bytes(),
                    timestamp,
                    body.as_bytes()
                )
            )
        );
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["event_id"],
            id
        );
        if standing {
            let event: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                event["data"].get("restricted_since_revision"),
                Some(&Value::Null)
            );
        }
        if attempt == 0 {
            original = Some((id, body));
            assert!(
                diagnostics(&db)
                    .await
                    .unwrap()
                    .oldest_pending_age_seconds
                    .is_some()
            );
            db.collection::<Document>(COLLECTION_NAME)
                .update_one(doc! {}, doc! {"$set":{"due_at":bson::DateTime::now()}})
                .await
                .unwrap();
        } else {
            assert_eq!(original.as_ref(), Some(&(id, body)));
        }
    }
    assert!(received.try_recv().is_err());
    assert!(events(&db).await.is_empty());
    task.abort();
    db.drop().await.unwrap();
}

#[test]
fn identity_signatures_and_published_standard_webhook_vectors() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // spec/signing/vectors.json uses Standard Webhooks. The identity receiver
    // uses raw secret text, a decimal timestamp alone and a hex digest.
    let secret = "whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    let key = STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap())
        .unwrap();
    for (body, standard, identity) in [
        (
            r#"[{"specversion":"1.0","id":"evt_01kd2yq6v8w3x5z7a9b1c2d3e5"}]"#,
            "IEoaAbTFCn05aRTDzRxPvubtfjym6FQRbwO+1Kotzz8=",
            "cdcc1091dc5526da258dd90ac7063b7b99c679dad1cd5ada99c4b90f679e4b4b",
        ),
        (
            r#"[{"note":"部門 é 🚀"}]"#,
            "gDf0T9VhNCNkA0jPUdZ/uTRljEm0+fPpE7m6qnbcNmo=",
            "ddf78fdd8cf873ac66cbfef6410ac41e5e3af97fcf3bcb971afb85c67f5b682b",
        ),
    ] {
        let mac = webhook::compute_timestamped_signature(
            &key,
            "dlv_01kd2yq6v8w3x5z7a9b1c2d3e4.1797940800",
            body.as_bytes(),
        );
        assert_eq!(STANDARD.encode(hex::decode(mac).unwrap()), standard);
        assert_eq!(
            webhook::compute_timestamped_signature(
                secret.as_bytes(),
                "1797940800",
                body.as_bytes()
            ),
            identity
        );
    }
}

#[tokio::test]
async fn standing_hints_pin_one_receiver_and_stop_on_rebinding_or_rotation() {
    let (db, user, client) = fixture("standing_event").await;
    let other = Uuid::new_v4().to_string();
    let service = Uuid::new_v4().to_string();
    let settings =
        db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME);
    settings
        .insert_one(doc! {"_id":&service,"standing_receiver_client_id":&client})
        .await
        .unwrap();
    db.collection::<Document>(CLIENTS)
        .insert_one(doc! {"_id":&other,"is_active":true,"identity_event_generation":"second"})
        .await
        .unwrap();
    let secret = crate::crypto::token::generate_random_token();
    enable(&db, &client, "https://example.invalid/hook", &secret).await;
    let mut tx = super::super::transaction_service::begin_journaled(&db)
        .await
        .unwrap();
    standing_changed(&db, &mut tx, &client, &service, &user, 7, Some(5))
        .await
        .unwrap();
    tx.commit_transaction().await.unwrap();
    let bodies = events(&db).await;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["event_type"], "billing.standing_changed");
    assert_eq!(
        bodies[0]["data"],
        json!({"user_id":user,"service_id":service,"standing_revision":"7","restricted_since_revision":"5"})
    );
    let row = claim(&db).await.unwrap().unwrap();
    assert_eq!(row.client_id, client);
    settings
        .update_one(doc! {}, doc! {"$set":{"standing_receiver_client_id":other}})
        .await
        .unwrap();
    let keys = test_encryption_keys();
    assert!(matches!(
        send(&db, &keys, &row).await.unwrap(),
        Outcome::Failed
    ));
    settings
        .update_one(
            doc! {},
            doc! {"$set":{"standing_receiver_client_id":&client}},
        )
        .await
        .unwrap();
    enable(&db, &client, "https://example.invalid/hook", &secret).await;
    assert!(matches!(
        send(&db, &keys, &row).await.unwrap(),
        Outcome::Failed
    ));
    db.drop().await.unwrap();
}

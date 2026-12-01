//! Isolated production-service regressions. Every test owns its database and UUIDs.
use super::*;
use crate::{
    models::user::{User, UserType},
    test_utils::*,
};

const SECRET: &str = "synthetic-browser-client-secret-at-least-32-bytes";
const VERIFIER: &str = "synthetic-pkce-verifier-with-at-least-forty-three-characters";

async fn fixture(label: &str) -> (AppState, Registration) {
    let db = connect_test_database(label).await.unwrap();
    let id = Uuid::new_v4().to_string();
    let mut config = test_app_config();
    config.frontend_url = "https://issuer.example.test".into();
    config.base_url = "https://api.example.test".into();
    config.jwt_issuer = "https://issuer-api.example.test".into();
    config.browser_sso.isolated_cookies = true;
    config.browser_sso.restricted_client_id = Some(id.clone());
    let client = Registration {
        id,
        redirect_uri: format!("https://rp.example.test{CALLBACK_PATH}"),
        secret_hash: hash_token(SECRET),
        revision: Uuid::new_v4().to_string(),
        active: true,
    };
    clients(&db).insert_one(&client).await.unwrap();
    (test_app_state_with_config(db, config), client)
}

async fn person(state: &AppState, client: &Registration) -> (AuthUser, ProtectedConsentRef) {
    let id = Uuid::new_v4().to_string();
    state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&id, UserType::Person))
        .await
        .unwrap();
    let session = super::super::token_service::create_browser_session(
        &state.db, &id, None, None, None, false, None, true,
    )
    .await
    .unwrap();
    let mut auth = test_auth_user(&id);
    auth.session_id = Some(Uuid::parse_str(&session.session_id).unwrap());
    let consent = super::super::consent_service::grant_consent_with_services(
        &state.db,
        &id,
        &client.id,
        "openid",
        Some(vec![]),
    )
    .await
    .unwrap();
    (
        auth,
        super::super::consent_service::protected_reference(&consent).unwrap(),
    )
}

async fn issue(
    state: &AppState,
    client: &Registration,
    auth: &AuthUser,
    consent: &ProtectedConsentRef,
) -> String {
    issue_code(
        state,
        client,
        auth,
        &pkce(VERIFIER),
        "synthetic-nonce",
        consent,
    )
    .await
    .unwrap()
}

async fn exchange(
    state: &AppState,
    client: &Registration,
    code: &str,
) -> AppResult<RestrictedTokens> {
    redeem(
        state,
        &client.id,
        SECRET,
        code,
        &client.redirect_uri,
        VERIFIER,
    )
    .await
}

#[tokio::test]
async fn restricted_consent_label_coexists_with_ordinary_authorization_status() {
    let (state, client) = fixture("sso_consent_display").await;
    let (auth, _) = person(&state, &client).await;
    let ordinary = Uuid::new_v4().to_string();
    state
        .db
        .collection::<Document>(OAUTH_CLIENTS)
        .insert_one(doc! {
            "_id": &ordinary, "client_name": "Synthetic ordinary app", "is_active": true,
            "allowed_scopes": "openid proxy machine", "machine_external_security_revision": 0_i64,
        })
        .await
        .unwrap();
    super::super::consent_service::grant_consent_with_services(
        &state.db,
        &auth.user_id.to_string(),
        &ordinary,
        "openid proxy",
        Some(vec![]),
    )
    .await
    .unwrap();
    let displays = super::super::consent_service::list_user_consent_displays(
        &state.db,
        &auth.user_id.to_string(),
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        displays.client_names.get(&client.id).map(String::as_str),
        Some(DISPLAY_NAME)
    );
    assert_eq!(
        displays.client_names.get(&ordinary).map(String::as_str),
        Some("Synthetic ordinary app")
    );
    assert!(!displays.authorizations.contains_key(&client.id));
    assert!(matches!(
        displays.authorizations[&ordinary].status,
        super::super::machine_external_grant_service::AppAuthorizationStatus::PartiallyAuthorized
    ));
    assert!(displays.authorizations[&ordinary].required_action.is_some());
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn consent_disconnect_and_regrant_never_resurrect_codes_or_grants() {
    let (state, client) = fixture("sso_consent_regrant").await;
    let (auth, reference) = person(&state, &client).await;
    let code = issue(&state, &client, &auth, &reference).await;
    let pending = issue(&state, &client, &auth, &reference).await;
    let tokens = exchange(&state, &client, &code).await.unwrap();
    assert_eq!(
        subject(&state, &tokens.access_token).await.unwrap(),
        auth.user_id.to_string()
    );
    assert!(
        status(&state, &client.id, SECRET, &tokens.federation_grant)
            .await
            .unwrap()
    );
    let displays = super::super::consent_service::list_user_consent_displays(
        &state.db,
        &auth.user_id.to_string(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        displays.client_names.get(&client.id).map(String::as_str),
        Some(DISPLAY_NAME)
    );
    super::super::consent_service::revoke_consent(&state.db, &auth.user_id.to_string(), &client.id)
        .await
        .unwrap();
    let fresh = super::super::consent_service::grant_consent_with_services(
        &state.db,
        &auth.user_id.to_string(),
        &client.id,
        "openid",
        Some(vec![]),
    )
    .await
    .unwrap();
    let fresh = super::super::consent_service::protected_reference(&fresh).unwrap();
    assert_ne!(reference, fresh);
    assert!(exchange(&state, &client, &pending).await.is_err());
    assert!(
        issue_code(
            &state,
            &client,
            &auth,
            &pkce(VERIFIER),
            "old-decision",
            &reference
        )
        .await
        .is_err()
    );
    assert!(subject(&state, &tokens.access_token).await.is_err());
    assert!(
        !status(&state, &client.id, SECRET, &tokens.federation_grant)
            .await
            .unwrap()
    );
    let current = exchange(
        &state,
        &client,
        &issue(&state, &client, &auth, &fresh).await,
    )
    .await
    .unwrap();
    assert!(
        status(&state, &client.id, SECRET, &current.federation_grant)
            .await
            .unwrap()
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn scope_expiry_and_legacy_unbound_records_fail_closed() {
    let (state, client) = fixture("sso_consent_validity").await;
    let (auth, reference) = person(&state, &client).await;
    let code = issue(&state, &client, &auth, &reference).await;
    let tokens = exchange(&state, &client, &code).await.unwrap();
    let pending = issue(&state, &client, &auth, &reference).await;
    for change in [
        doc! {"scopes": "profile"},
        doc! {"scopes": "openid", "expires_at": bson::DateTime::from_millis(0)},
    ] {
        state
            .db
            .collection::<Document>(CONSENTS)
            .update_one(doc! {"_id": &reference.consent_id}, doc! {"$set": change})
            .await
            .unwrap();
        assert!(exchange(&state, &client, &pending).await.is_err());
        assert!(subject(&state, &tokens.access_token).await.is_err());
        assert!(
            !status(&state, &client.id, SECRET, &tokens.federation_grant)
                .await
                .unwrap()
        );
    }
    state
        .db
        .collection::<Document>(CONSENTS)
        .update_one(
            doc! {"_id": &reference.consent_id},
            doc! {"$set": {"expires_at": bson::Bson::Null}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<Document>(CODES)
        .update_one(
            doc! {"_id": hash_token(&pending)},
            doc! {"$unset": {"protected_consent": ""}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<Document>(GRANTS)
        .update_one(
            doc! {"_id": hash_token(&tokens.federation_grant)},
            doc! {"$unset": {"protected_consent": ""}},
        )
        .await
        .unwrap();
    assert!(exchange(&state, &client, &pending).await.is_err());
    assert!(subject(&state, &tokens.access_token).await.is_err());
    assert!(
        !status(&state, &client.id, SECRET, &tokens.federation_grant)
            .await
            .unwrap()
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn distinct_users_redeem_simultaneously_and_each_code_is_single_use() {
    let (state, client) = fixture("sso_concurrent_codes").await;
    let (first, r1) = person(&state, &client).await;
    let (second, r2) = person(&state, &client).await;
    let c1 = issue(&state, &client, &first, &r1).await;
    let c2 = issue(&state, &client, &second, &r2).await;
    let (t1, t2) = tokio::join!(
        exchange(&state, &client, &c1),
        exchange(&state, &client, &c2)
    );
    let (t1, t2) = (t1.unwrap(), t2.unwrap());
    assert_eq!(
        subject(&state, &t1.access_token).await.unwrap(),
        first.user_id.to_string()
    );
    assert_eq!(
        subject(&state, &t2.access_token).await.unwrap(),
        second.user_id.to_string()
    );
    let code = issue(&state, &client, &first, &r1).await;
    let (one, two) = tokio::join!(
        exchange(&state, &client, &code),
        exchange(&state, &client, &code)
    );
    assert_eq!(usize::from(one.is_ok()) + usize::from(two.is_ok()), 1);
    assert_eq!(
        state
            .db
            .collection::<Document>(GRANTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        3
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn ordinary_source_expiry_and_removal_preserve_grant_but_security_revocation_does_not() {
    let (state, client) = fixture("sso_source_independence").await;
    let (auth, reference) = person(&state, &client).await;
    let tokens = exchange(
        &state,
        &client,
        &issue(&state, &client, &auth, &reference).await,
    )
    .await
    .unwrap();
    let source = auth.session_id.unwrap().to_string();
    state
        .db
        .collection::<Document>(SESSIONS)
        .update_one(
            doc! {"_id": &source},
            doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert!(
        status(&state, &client.id, SECRET, &tokens.federation_grant)
            .await
            .unwrap()
    );
    state
        .db
        .collection::<Document>(SESSIONS)
        .delete_one(doc! {"_id": &source})
        .await
        .unwrap();
    assert!(
        status(&state, &client.id, SECRET, &tokens.federation_grant)
            .await
            .unwrap()
    );
    super::super::transaction_service::run_db_only(
        &state.db,
        &(&state.db, &source),
        |tx, (db, source)| Box::pin(async move { revoke_source(db, tx, source).await }),
    )
    .await
    .unwrap();
    assert!(
        !status(&state, &client.id, SECRET, &tokens.federation_grant)
            .await
            .unwrap()
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn consent_revocation_races_cannot_publish_live_old_authority() {
    let (state, client) = fixture("sso_consent_races").await;
    let (auth, reference) = person(&state, &client).await;
    let code = issue(&state, &client, &auth, &reference).await;
    let user = auth.user_id.to_string();
    let (redemption, revocation) = tokio::join!(
        exchange(&state, &client, &code),
        super::super::consent_service::revoke_consent(&state.db, &user, &client.id)
    );
    revocation.unwrap();
    if let Ok(tokens) = redemption {
        assert!(
            !status(&state, &client.id, SECRET, &tokens.federation_grant)
                .await
                .unwrap()
        );
        assert!(subject(&state, &tokens.access_token).await.is_err());
    }
    assert!(exchange(&state, &client, &code).await.is_err());
    state.db.drop().await.unwrap();
}

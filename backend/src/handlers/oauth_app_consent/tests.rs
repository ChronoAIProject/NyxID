use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request as HttpRequest,
};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    models::{
        authorization_code, consent, downstream_service, oauth_client, security_effect_intent,
        session, user, user_service,
    },
    services::{consent_service, oauth_client_service, token_service},
    test_utils::{
        connect_transaction_test_database, test_app_state, test_auth_user,
        test_auto_connected_catalog_service, test_user, test_user_service,
    },
};

mod after_press;
mod slugs;

const PREPARE: &str = "/api/v1/users/me/app-consent/prepare";
const ALLOW: &str = "/api/v1/users/me/app-consent/allow";

struct Fixture {
    app: Router,
    state: AppState,
    cookie: String,
    sid: String,
    owner: String,
    client: String,
    service: String,
}

impl Fixture {
    async fn new() -> Self {
        let db = connect_transaction_test_database("app_consent").await;
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        let state = test_app_state(db.clone());
        let owner = Uuid::new_v4().to_string();
        db.collection::<user::User>(user::COLLECTION_NAME)
            .insert_one(test_user(&owner, user::UserType::Person))
            .await
            .unwrap();
        let login = token_service::create_session(&db, &owner, None, None)
            .await
            .unwrap();
        let (client, _) = oauth_client_service::create_client(
            &db,
            "Review app",
            &[],
            "confidential",
            &owner,
            "",
            "openid profile email roles proxy machine offline_access urn:nyxid:scope:broker_binding",
            oauth_client::ScopeProvenance::Explicit,
            false,
            None,
            None,
            &[],
        )
        .await
        .unwrap();
        let catalog = test_auto_connected_catalog_service();
        db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();
        db.collection::<Document>(oauth_client::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&client.id},
                doc! {"$set":{"caller_service_id":catalog.id,"client_key_renewal_enabled":true}},
            )
            .await
            .unwrap();
        let service = Uuid::new_v4().to_string();
        db.collection::<user_service::UserService>(user_service::COLLECTION_NAME)
            .insert_one(test_user_service(
                &service,
                &owner,
                "my-connection",
                &Uuid::new_v4().to_string(),
                None,
                None,
            ))
            .await
            .unwrap();
        let (public, private) = crate::routes::build_router_with_state(state.clone());
        Self {
            app: public.merge(private).with_state(state.clone()),
            state,
            cookie: login.session_token,
            sid: login.session_id,
            owner,
            client: client.id,
            service,
        }
    }

    fn request(&self) -> Value {
        json!({"client_id":self.client,"service_ids":[self.service]})
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let (status, value, _) = self.with_access_header(path, body).await;
        (status, value)
    }

    async fn with_access_header(
        &self,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value, Option<String>) {
        let origin = url::Url::parse(&self.state.config.frontend_url)
            .unwrap()
            .origin()
            .ascii_serialization();
        let response = self
            .app
            .clone()
            .oneshot(
                HttpRequest::post(path)
                    .header(header::ORIGIN, origin)
                    .header(header::COOKIE, format!("nyx_session={}", self.cookie))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        assert!(!response.headers().contains_key(header::LOCATION));
        let access = response.headers().get(ACCESS_HEADER).map(|value| {
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            value.to_str().unwrap().to_owned()
        });
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or_default(),
            access,
        )
    }

    async fn decision(&self) -> Value {
        let (status, body) = self.post(PREPARE, self.request()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["scopes"], "email openid profile proxy roles");
        assert_eq!(body["services"][0]["id"], self.service);
        assert_eq!(body["services"][0]["name"], "my-connection");
        json!({"review":body["review"], "service_ids":[self.service]})
    }

    async fn grant(&self) -> Option<consent::Consent> {
        self.state
            .db
            .collection::<consent::Consent>(consent::COLLECTION_NAME)
            .find_one(doc! {"user_id":&self.owner,"client_id":&self.client})
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn simultaneous_allow_records_one_grant_and_one_activity_without_code_or_redirect() {
    let f = Fixture::new().await;
    let decision = f.decision().await;
    let (a, b) = tokio::join!(
        f.post(ALLOW, decision.clone()),
        f.post(ALLOW, decision.clone())
    );
    assert_eq!((a.0, b.0), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
    let grant = f.grant().await.unwrap();
    assert!(!grant.allow_all_services);
    assert_eq!(
        grant.allowed_service_ids.as_deref(),
        Some(std::slice::from_ref(&f.service))
    );
    assert_eq!(grant.scopes, "email openid profile proxy roles");
    assert_eq!(f.post(ALLOW, decision).await.0, StatusCode::NO_CONTENT);
    assert_eq!(f.grant().await.unwrap().write_version, grant.write_version);
    assert_eq!(f.state.db.collection::<Document>(security_effect_intent::COLLECTION_NAME)
        .count_documents(doc!{"event.event_type":"oauth_consent_granted","event.event_data.client_id":&f.client})
        .await.unwrap(),1);
    assert_eq!(
        f.state
            .db
            .collection::<Document>(authorization_code::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let list = consent_service::list_user_consents(&f.state.db, &f.owner)
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn allow_adds_to_live_grant_and_a_withdrawal_invalidates_every_open_review() {
    let f = Fixture::new().await;
    let first = f.decision().await;
    let other = Uuid::new_v4().to_string();
    consent_service::grant_consent_with_services(
        &f.state.db,
        &f.owner,
        &f.client,
        "email",
        Some(vec![other.clone()]),
    )
    .await
    .unwrap();
    let second = f.decision().await;
    assert_eq!(
        f.post(ALLOW, second.clone()).await.0,
        StatusCode::NO_CONTENT
    );
    let grant = f.grant().await.unwrap();
    assert_eq!(grant.scopes, "email openid profile proxy roles");
    assert_eq!(
        grant.allowed_service_ids,
        Some(consent_service::normalize_service_ids(&[
            other,
            f.service.clone()
        ]))
    );
    consent_service::revoke_consent(&f.state.db, &f.owner, &f.client)
        .await
        .unwrap();
    for stale in [first, second] {
        assert_eq!(f.post(ALLOW, stale).await.0, StatusCode::CONFLICT);
        assert!(f.grant().await.is_none());
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn forged_fields_foreign_or_removed_services_and_disabled_apps_fail_closed() {
    let f = Fixture::new().await;
    for field in ["key_id", "scope", "redirect_uri", "allow_all_services"] {
        let mut forged = f.request();
        forged[field] = json!("extra");
        assert!(f.post(PREPARE, forged).await.0.is_client_error());
    }
    let decision = f.decision().await;
    let services = f
        .state
        .db
        .collection::<Document>(user_service::COLLECTION_NAME);
    services
        .update_one(doc! {"_id":&f.service}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        f.post(ALLOW, decision.clone()).await.0,
        StatusCode::CONFLICT
    );
    services
        .update_one(
            doc! {"_id":&f.service},
            doc! {"$set":{"is_active":true,"user_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    assert_eq!(f.post(PREPARE, f.request()).await.0, StatusCode::CONFLICT);
    services
        .update_one(doc! {"_id":&f.service}, doc! {"$set":{"user_id":&f.owner}})
        .await
        .unwrap();
    let apps = f
        .state
        .db
        .collection::<Document>(oauth_client::COLLECTION_NAME);
    apps.update_one(
        doc! {"_id":&f.client},
        doc! {"$set":{"allowed_scopes":"openid profile"}},
    )
    .await
    .unwrap();
    assert_eq!(
        f.post(ALLOW, decision.clone()).await.0,
        StatusCode::CONFLICT
    );
    apps.update_one(
        doc! {"_id":&f.client},
        doc! {"$unset":{"caller_service_id":""},"$set":{"allowed_scopes":crate::services::oauth_broker_service::caller::SCOPE}},
    )
    .await
    .unwrap();
    assert_eq!(f.post(PREPARE, f.request()).await.0, StatusCode::CONFLICT);
    assert_eq!(f.post(ALLOW, decision).await.0, StatusCode::CONFLICT);
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn approval_is_bound_to_a_live_person_session_and_the_exact_review() {
    let mut f = Fixture::new().await;
    let decision = f.decision().await;
    assert!(
        f.post(ALLOW, json!({"review":"changed","service_ids":[]}))
            .await
            .0
            .is_client_error()
    );
    let second = token_service::create_session(&f.state.db, &f.owner, None, None)
        .await
        .unwrap();
    let first = std::mem::replace(&mut f.cookie, second.session_token);
    assert_eq!(
        f.post(ALLOW, decision.clone()).await.0,
        StatusCode::CONFLICT
    );
    f.cookie = first;
    f.state
        .db
        .collection::<Document>(session::COLLECTION_NAME)
        .update_one(doc! {"_id":&f.sid}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(f.post(ALLOW, decision).await.0.is_client_error());
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn only_a_first_party_cookie_and_frontend_fetch_can_decide() {
    let state = crate::test_utils::test_app_state_no_db().await;
    let mut auth = test_auth_user(&Uuid::new_v4().to_string());
    auth.session_id = Some(Uuid::new_v4());
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ORIGIN,
        url::Url::parse(&state.config.frontend_url)
            .unwrap()
            .origin()
            .ascii_serialization()
            .parse()
            .unwrap(),
    );
    use crate::mw::auth::AuthMethod;
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::AccessToken,
        AuthMethod::ServiceAccount,
        AuthMethod::Delegated,
        AuthMethod::Relay,
    ] {
        auth.auth_method = method;
        assert!(browser(&state, &auth, &headers).is_err());
    }
    auth.auth_method = AuthMethod::Session;
    assert!(browser(&state, &auth, &headers).is_ok());
    headers.insert("sec-fetch-dest", "iframe".parse().unwrap());
    assert!(browser(&state, &auth, &headers).is_err());
    headers.remove("sec-fetch-dest");
    headers.insert(header::ORIGIN, "https://foreign.example".parse().unwrap());
    assert!(browser(&state, &auth, &headers).is_err());
    assert!(browser(&state, &auth, &HeaderMap::new()).is_err());
}

#[tokio::test]
async fn an_unrestricted_grant_cannot_be_silently_reused_or_shrunk() {
    let f = Fixture::new().await;
    let unflagged = f.decision().await;
    let grant = consent_service::grant_consent_with_services(
        &f.state.db,
        &f.owner,
        &f.client,
        "openid profile email roles proxy offline_access",
        None,
    )
    .await
    .unwrap();
    assert_eq!(f.post(ALLOW, unflagged).await.0, StatusCode::CONFLICT);
    let (status, prepared) = f.post(PREPARE, f.request()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(prepared["replaces_all"], true);
    let mut forged = f.request();
    forged["replaces_all"] = json!(false);
    assert!(f.post(PREPARE, forged).await.0.is_client_error());
    let current = f.grant().await.unwrap();
    assert!(current.allow_all_services);
    assert_eq!(current.write_version, grant.write_version);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_adds_missing_scopes_keeps_expiry_and_replays_only_its_own_write() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    consent_service::grant_consent_with_services(
        db,
        &f.owner,
        &f.client,
        "openid profile email roles offline_access",
        None,
    )
    .await
    .unwrap();
    let stale = f.decision().await;
    let expires =
        mongodb::bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::days(2));
    db.collection::<Document>(consent::COLLECTION_NAME)
        .update_one(
            doc! {"client_id":&f.client},
            doc! {"$set":{"expires_at":expires}},
        )
        .await
        .unwrap();
    assert_eq!(f.post(ALLOW, stale).await.0, StatusCode::CONFLICT);
    let before = f.grant().await.unwrap();
    assert!(before.allow_all_services);
    let decision = f.decision().await;
    let other = f.decision().await;
    let (a, b) = tokio::join!(
        f.post(ALLOW, decision.clone()),
        f.post(ALLOW, decision.clone())
    );
    assert_eq!((a.0, b.0), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
    let after = f.grant().await.unwrap();
    assert!(!after.allow_all_services);
    assert_eq!(
        after.allowed_service_ids.as_deref(),
        Some(std::slice::from_ref(&f.service))
    );
    assert_eq!(after.id, before.id);
    assert_ne!(after.revision, before.revision);
    assert_eq!(
        after.scopes,
        "email offline_access openid profile proxy roles"
    );
    assert_eq!(after.expires_at, Some(expires.to_chrono()));
    assert_eq!(
        f.post(ALLOW, decision.clone()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(f.post(ALLOW, other).await.0, StatusCode::CONFLICT);
    assert_eq!(f.grant().await.unwrap(), after);
    assert_eq!(db.collection::<Document>(security_effect_intent::COLLECTION_NAME)
        .count_documents(doc!{"event.event_type":"oauth_consent_granted","event.event_data.client_id":&f.client,
          "event.event_data.replaces_all":true}).await.unwrap(),1);
    consent_service::revoke_consent(db, &f.owner, &f.client)
        .await
        .unwrap();
    assert_eq!(f.post(ALLOW, decision).await.0, StatusCode::CONFLICT);
    assert!(f.grant().await.is_none());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn an_app_only_link_and_an_empty_choice_keep_unrestricted_access() {
    let f = Fixture::new().await;
    consent_service::grant_consent_with_services(
        &f.state.db,
        &f.owner,
        &f.client,
        "openid profile email roles proxy",
        None,
    )
    .await
    .unwrap();
    let (status, review) = f
        .post(PREPARE, json!({"client_id":f.client,"service_ids":[]}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review, json!({"unchanged":true}));
    let before = f.grant().await.unwrap();
    let mut empty = f.decision().await;
    empty["service_ids"] = json!([]);
    assert_eq!(f.post(ALLOW, empty).await.0, StatusCode::CONFLICT);
    assert!(before.allow_all_services);
    assert_eq!(f.grant().await.unwrap(), before);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn app_only_review_records_an_explicit_empty_list_including_on_legacy_grants() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    let grants = db.collection::<Document>(consent::COLLECTION_NAME);
    let request = json!({"client_id":f.client,"service_ids":[]});
    for legacy in [false, true] {
        if legacy {
            grants
                .update_one(
                    doc! {"client_id":&f.client},
                    doc! {"$unset":{"allowed_service_ids":1}},
                )
                .await
                .unwrap();
        }
        let (status, review) = f.post(PREPARE, request.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(review["services"], json!([]));
        let decision = json!({"review":review["review"],"service_ids":[]});
        assert_eq!(
            f.post(ALLOW, decision.clone()).await.0,
            StatusCode::NO_CONTENT
        );
        let grant = f.grant().await.unwrap();
        assert!(!grant.allow_all_services);
        assert_eq!(grant.allowed_service_ids, Some(vec![]));
        assert_eq!(f.post(ALLOW, decision).await.0, StatusCode::NO_CONTENT);
        assert_eq!(f.grant().await.unwrap().write_version, grant.write_version);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_review_cannot_authorize_an_app_that_cannot_exchange() {
    let f = Fixture::new().await;
    let decision = f.decision().await;
    let db = &f.state.db;
    let clients = db.collection::<Document>(oauth_client::COLLECTION_NAME);
    for update in [
        doc! {"client_key_renewal_enabled":false},
        doc! {"client_key_renewal_enabled":true,"allowed_scopes":"openid proxy"},
    ] {
        clients
            .update_one(doc! {"_id":&f.client}, doc! {"$set":update})
            .await
            .unwrap();
        assert_eq!(f.post(PREPARE, f.request()).await.0, StatusCode::CONFLICT);
        assert_eq!(
            f.post(ALLOW, decision.clone()).await.0,
            StatusCode::CONFLICT
        );
    }
    assert!(f.grant().await.is_none());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn app_consent_rechecks_mfa_on_open_and_approval() {
    let f = Fixture::new().await;
    let decision = f.decision().await;
    let db = &f.state.db;
    db.collection::<Document>(user::COLLECTION_NAME)
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"mfa_enabled":true}})
        .await
        .unwrap();
    let sessions = db.collection::<Document>(session::COLLECTION_NAME);
    sessions
        .update_one(
            doc! {"_id":&f.sid},
            doc! {"$set":{"mfa_assured":false},"$unset":{"mfa_exemption":""}},
        )
        .await
        .unwrap();
    assert!(f.post(PREPARE, f.request()).await.0.is_client_error());
    assert!(f.post(ALLOW, decision.clone()).await.0.is_client_error());
    assert!(f.grant().await.is_none());
    sessions
        .update_one(
            doc! {"_id":&f.sid},
            // The refused requests ended this session.
            doc! {"$set":{"mfa_assured":true,"revoked":false}},
        )
        .await
        .unwrap();
    assert_eq!(f.post(ALLOW, decision).await.0, StatusCode::NO_CONTENT);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn machine_warning_tracks_the_live_app_grant_and_its_replacement() {
    use crate::models::machine_external_grant as machines;
    let f = Fixture::new().await;
    let db = &f.state.db;
    let grant = consent_service::grant_consent_with_services(
        db,
        &f.owner,
        &f.client,
        "openid profile email roles proxy machine",
        None,
    )
    .await
    .unwrap();
    let (_, before) = f.post(PREPARE, f.request()).await;
    assert_eq!(before["ends_machine_access"], false);
    let now = chrono::Utc::now();
    let rows = db.collection::<machines::MachineExternalGrant>(machines::COLLECTION_NAME);
    rows.insert_one(machines::MachineExternalGrant {
        id: Uuid::new_v4().to_string(),
        user_id: f.owner.clone(),
        binding: machines::ExternalGrantBinding::OAuth {
            oauth_client_id: f.client.clone(),
            consent_id: grant.id,
            consent_revision: grant.revision.unwrap(),
        },
        policy: Default::default(),
        restrictions: Default::default(),
        revision: 1,
        status: machines::GrantStatus::Active,
        admission_fence: 0,
        user_security_revision: 0,
        client_security_revision: Some(0),
        expires_at: now - chrono::Duration::days(1),
        created_at: now - chrono::Duration::days(2),
        updated_at: now - chrono::Duration::days(2),
        revoked_at: None,
        revoked_reason: None,
    })
    .await
    .unwrap();
    assert_eq!(
        f.post(PREPARE, f.request()).await.1["ends_machine_access"],
        false
    );
    let expires = mongodb::bson::DateTime::from_chrono(now + chrono::Duration::days(1));
    rows.update_one(
        doc! {"user_id":&f.owner},
        doc! {"$set":{"expires_at":expires}},
    )
    .await
    .unwrap();
    assert_eq!(
        f.post(
            ALLOW,
            json!({"review":before["review"],"service_ids":[f.service]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, shown) = f.post(PREPARE, f.request()).await;
    assert_eq!(shown["ends_machine_access"], true);
    let decision = json!({"review":shown["review"],"service_ids":[f.service]});
    for _ in 0..2 {
        assert_eq!(
            f.post(ALLOW, decision.clone()).await.0,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        rows.count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.post(PREPARE, f.request()).await.1["ends_machine_access"],
        false
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn one_active_app_per_caller_service_including_concurrent_saves_and_reactivation() {
    use crate::services::{
        audit_service::required,
        oauth_client_service::{AdminSettings, AdminUpdateClient, admin_update_client},
    };
    fn service(id: &str) -> AdminUpdateClient<'_> {
        AdminUpdateClient {
            settings: Some(AdminSettings {
                caller_service_id: Some(id),
                binding_idle_days: None,
                first_party_management: None,
                organization_directory_enabled: None,
                client_key_renewal_enabled: None,
                receiver: None,
                intent: required::intent(None, "admin_oauth_client_updated", None).unwrap(),
            }),
            ..Default::default()
        }
    }
    let f = Fixture::new().await;
    let db = &f.state.db;
    let (second, _) = oauth_client_service::create_client(
        db,
        "Second",
        &[],
        "confidential",
        &f.owner,
        "",
        "openid profile email roles proxy",
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let id = oauth_client_service::get_client(db, &f.client)
        .await
        .unwrap()
        .caller_service_id
        .unwrap();
    admin_update_client(db, &f.client, service(""))
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        admin_update_client(db, &f.client, service(&id)),
        admin_update_client(db, &second.id, service(&id))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let (first, other) = if a.is_ok() {
        (&f.client, &second.id)
    } else {
        (&second.id, &f.client)
    };
    assert!(
        oauth_client_service::get_client(db, other)
            .await
            .unwrap()
            .caller_service_id
            .is_none()
    );
    admin_update_client(
        db,
        first,
        AdminUpdateClient {
            is_active: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    admin_update_client(db, other, service(&id)).await.unwrap();
    assert!(
        admin_update_client(
            db,
            first,
            AdminUpdateClient {
                is_active: Some(true),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(
        !oauth_client_service::get_client(db, first)
            .await
            .unwrap()
            .is_active
    );
    admin_update_client(db, other, service("")).await.unwrap();
    let active = admin_update_client(
        db,
        first,
        AdminUpdateClient {
            is_active: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(active.caller_service_id.as_deref(), Some(id.as_str()));

    admin_update_client(
        db,
        first,
        AdminUpdateClient {
            is_active: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(admin_update_client(db, first, service(&id)).await.is_err());
    let mut with_idle = service("");
    with_idle.settings.as_mut().unwrap().binding_idle_days = Some(7);
    assert!(admin_update_client(db, first, with_idle).await.is_err());
    admin_update_client(db, other, service(&id)).await.unwrap();
    let cleared = admin_update_client(db, first, service("")).await.unwrap();
    assert!(!cleared.is_active && cleared.caller_service_id.is_none());
    assert_eq!(
        oauth_client_service::get_client(db, other)
            .await
            .unwrap()
            .caller_service_id
            .as_deref(),
        Some(id.as_str())
    );
    let enabled = admin_update_client(
        db,
        first,
        AdminUpdateClient {
            is_active: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(enabled.is_active && enabled.caller_service_id.is_none());
    db.drop().await.unwrap();
}

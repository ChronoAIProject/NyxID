use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::IntoResponse,
};
use chrono::{Duration, Utc};
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    AppState,
    crypto::jwt,
    handlers::users,
    models::{api_key, api_key_credential, user},
    mw::auth::ProfileAccount,
    services::{
        api_key_credential_service, feature_flag_service, key_service, role_service, token_service,
    },
    test_utils::{connect_transaction_test_database, test_app_state, test_user},
};

mod authority;
mod disclosure;
mod request_variants;

const ME: &str = "/api/v1/users/me";
const IDENTITY: &str = "/api/v1/users/me?view=identity";
const OTHER_VIEW: &str = "/api/v1/users/me?view=profile";

struct Fixture {
    db: Database,
    app: Router,
    state: AppState,
    owner: user::User,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_db(connect_transaction_test_database("current_identity").await).await
    }

    async fn with_db(db: Database) -> Self {
        role_service::seed_system_roles(&db).await.unwrap();
        let mut owner = test_user(&Uuid::new_v4().to_string(), user::UserType::Person);
        owner.display_name = Some("Private display name".into());
        owner.avatar_url = Some("https://example.test/private/avatar".into());
        owner.password_hash = Some(Uuid::new_v4().to_string());
        owner.social_provider = Some("private-provider".into());
        owner.mfa_enabled = true;
        owner.is_admin = true;
        owner.last_login_at = Some(Utc::now());
        owner.profile_config.analytics.prompt_seen = true;
        let roles = role_service::get_platform_role_ids(&db).await.unwrap();
        owner.role_ids = vec![roles.admin];
        db.collection::<user::User>(user::COLLECTION_NAME)
            .insert_one(&owner)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let (_, routes) = super::build_router_with_state(state.clone());
        let app = routes.with_state(state.clone());
        Self {
            db,
            app,
            state,
            owner,
        }
    }

    async fn key(&self, scopes: &str, allow_all_services: bool) -> key_service::CreatedApiKey {
        key_service::create_api_key(
            &self.db,
            &self.owner.id,
            "Profile test fixture",
            scopes,
            None,
            None,
            None,
            None,
            Some(allow_all_services),
            None,
            Some(false),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    }

    fn parent_rows(&self) -> mongodb::Collection<Document> {
        self.db.collection(api_key::COLLECTION_NAME)
    }

    fn child_rows(&self) -> mongodb::Collection<Document> {
        self.db.collection(api_key_credential::COLLECTION_NAME)
    }

    async fn parent_update(&self, id: &str, set: Document) {
        self.parent_rows()
            .update_one(doc! {"_id": id}, doc! {"$set": set})
            .await
            .unwrap();
    }

    async fn child(&self, id: &str) -> (String, zeroize::Zeroizing<String>) {
        let parent = self
            .db
            .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
            .find_one(doc! {"_id": id})
            .await
            .unwrap()
            .unwrap();
        let child_id = Uuid::new_v4().to_string();
        let secret = api_key_credential_service::generate_secret();
        let mut session = self.db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        api_key_credential_service::issue(
            &self.db,
            &parent,
            &child_id,
            &Uuid::new_v4().to_string(),
            "Identity fixture",
            Utc::now() + Duration::hours(1),
            &secret,
            &mut session,
        )
        .await
        .unwrap();
        session.commit_transaction().await.unwrap();
        self.child_rows()
            .update_one(doc! {"_id": &child_id}, doc! {"$set": {"is_active": true}})
            .await
            .unwrap();
        (child_id, secret)
    }

    async fn send(&self, method: Method, path: &str, credential: Credential<'_>) -> Reply {
        let mut request = Request::builder().method(method).uri(path);
        request = match credential {
            Credential::Bearer(value) => {
                request.header(header::AUTHORIZATION, format!("Bearer {value}"))
            }
            Credential::TwoBearers(first, second) => request
                .header(header::AUTHORIZATION, format!("Bearer {first}"))
                .header(header::AUTHORIZATION, format!("Bearer {second}")),
            Credential::Header(value) => request.header("x-api-key", value),
            Credential::Cookie(value) => {
                request.header(header::COOKIE, format!("nyx_session={value}"))
            }
            Credential::BearerAndHeader(bearer, key) => request
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header("x-api-key", key),
            Credential::BearerAndCookie(bearer, cookie) => request
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header(header::COOKIE, format!("nyx_session={cookie}")),
            Credential::CookieAndHeader(cookie, key) => request
                .header(header::COOKIE, format!("nyx_session={cookie}"))
                .header("x-api-key", key),
            Credential::Absent => request,
        };
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        Reply {
            status: response.status(),
            headers: response.headers().clone(),
            bytes: to_bytes(response.into_body(), 1 << 20).await.unwrap(),
        }
    }

    async fn get(&self, value: &str) -> Reply {
        self.send(Method::GET, IDENTITY, Credential::Bearer(value))
            .await
    }

    async fn assert_plain_identity_refused(&self, credential: Credential<'_>) {
        for path in [
            ME,
            OTHER_VIEW,
            "/api/v1/users/me?view=identity&view=identity",
        ] {
            self.send(Method::GET, path, credential)
                .await
                .agent_key_refused();
        }
    }

    async fn assured_credentials(&self) -> (String, String) {
        let owner = Uuid::parse_str(&self.owner.id).unwrap();
        let session = token_service::create_session_with_transaction_and_assurance(
            &self.db,
            &self.owner.id,
            None,
            None,
            None,
            true,
        )
        .await
        .unwrap();
        let bearer = jwt::generate_access_token(
            &self.state.jwt_keys,
            &self.state.config,
            &owner,
            "openid",
            Some(&jwt::RbacClaimData {
                roles: None,
                groups: None,
                permissions: None,
                sid: Some(session.session_id),
            }),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        (session.session_token, bearer)
    }

    async fn account_profile(&self) -> Reply {
        let stored = self
            .db
            .collection::<user::User>(user::COLLECTION_NAME)
            .find_one(doc! {"_id": &self.owner.id})
            .await
            .unwrap()
            .unwrap();
        let response = users::get_me(State(self.state.clone()), ProfileAccount(stored))
            .await
            .unwrap()
            .into_response();
        let status = response.status();
        let mut headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        headers.insert(
            header::CONTENT_LENGTH,
            header::HeaderValue::from(bytes.len()),
        );
        Reply {
            status,
            headers,
            bytes,
        }
    }

    async fn flag(&self, key: &str, enabled: bool) {
        feature_flag_service::set_platform_override(
            &self.db,
            key,
            &feature_flag_service::FlagTarget::Global,
            enabled,
            &self.owner.id,
        )
        .await
        .unwrap();
    }
}

#[derive(Clone, Copy)]
enum Credential<'a> {
    Bearer(&'a str),
    TwoBearers(&'a str, &'a str),
    Header(&'a str),
    Cookie(&'a str),
    BearerAndHeader(&'a str, &'a str),
    BearerAndCookie(&'a str, &'a str),
    CookieAndHeader(&'a str, &'a str),
    Absent,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap()
    }

    fn identity(&self, expected: Value) {
        assert_eq!(self.status, StatusCode::OK, "{:?}", self.bytes);
        assert_eq!(self.headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(self.headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(self.json(), expected);
    }

    fn refused(&self, status: StatusCode) {
        assert_eq!(self.status, status, "{:?}", self.bytes);
        if !self.bytes.is_empty() {
            let body = self.json();
            assert!(body.get("id").is_none());
            assert!(body.get("credential_type").is_none());
        }
    }

    fn agent_key_refused(&self) {
        self.refused(StatusCode::FORBIDDEN);
        let denial = self.json();
        assert_eq!(denial["error_code"], 1002);
        assert_eq!(
            denial["message"],
            "Forbidden: API keys cannot access this endpoint"
        );
        assert_eq!(denial["details"]["reason"], "credential_type_unsupported");
        assert_eq!(denial["details"]["credential_type"], "api_key");
    }
}

fn minimal(owner: &str, parent: &str, scopes: &[&str], all: bool, ids: &[&str]) -> Value {
    json!({
        "id": owner, "credential_type": "agent_key", "agent_key_id": parent,
        "scopes": scopes, "allow_all_services": all, "allowed_service_ids": ids, "status": "active"
    })
}

#[tokio::test]
async fn me_identity_agent_key_bearer_and_header_are_minimal() {
    let f = Fixture::new().await;
    for all in [false, true] {
        let agent = f.key("proxy", all).await;
        for credential in [
            Credential::Bearer(&agent.full_key),
            Credential::Header(&agent.full_key),
        ] {
            f.assert_plain_identity_refused(credential).await;
            f.send(Method::GET, IDENTITY, credential)
                .await
                .identity(minimal(&f.owner.id, &agent.id, &["proxy"], all, &[]));
        }
    }
    let organization = test_user(&Uuid::new_v4().to_string(), user::UserType::Org);
    f.db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(&organization)
        .await
        .unwrap();
    let agent = f.key("proxy", false).await;
    f.parent_update(&agent.id, doc! {"user_id": &organization.id})
        .await;
    f.get(&agent.full_key).await.identity(minimal(
        &organization.id,
        &agent.id,
        &["proxy"],
        false,
        &[],
    ));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_child_uses_live_parent_grants() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    let (child_id, child) = f.child(&agent.id).await;
    assert_ne!(child_id, agent.id);
    for credential in [Credential::Bearer(&child), Credential::Header(&child)] {
        f.assert_plain_identity_refused(credential).await;
    }
    f.get(&child)
        .await
        .identity(minimal(&f.owner.id, &agent.id, &["proxy"], false, &[]));
    f.parent_update(
        &agent.id,
        doc! {"scopes": "read  proxy read", "allowed_service_ids": ["two", "one", "two"]},
    )
    .await;
    f.send(Method::GET, IDENTITY, Credential::Header(&child))
        .await
        .identity(minimal(
            &f.owner.id,
            &agent.id,
            &["proxy", "read"],
            false,
            &["one", "two"],
        ));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_invalid_revoked_and_expired_are_unauthorized() {
    let f = Fixture::new().await;
    const UNAUTHORIZED: StatusCode = StatusCode::UNAUTHORIZED;
    f.send(Method::GET, ME, Credential::Absent)
        .await
        .refused(UNAUTHORIZED);
    f.send(Method::GET, IDENTITY, Credential::Header("malformed"))
        .await
        .refused(UNAUTHORIZED);
    let unknown = api_key_credential_service::generate_secret();
    f.get(&unknown).await.refused(UNAUTHORIZED);
    for change in [
        doc! {"is_active": false},
        doc! {"expires_at": DateTime::from_millis(0)},
    ] {
        let agent = f.key("proxy", false).await;
        let (_, child) = f.child(&agent.id).await;
        f.parent_update(&agent.id, change).await;
        f.get(&agent.full_key).await.refused(UNAUTHORIZED);
        f.get(&child).await.refused(UNAUTHORIZED);
    }
    let agent = f.key("proxy", false).await;
    for change in [
        doc! {"is_active": false},
        doc! {"expires_at": DateTime::from_millis(0)},
    ] {
        let (id, child) = f.child(&agent.id).await;
        f.child_rows()
            .update_one(doc! {"_id": id}, doc! {"$set": change})
            .await
            .unwrap();
        f.get(&child).await.refused(UNAUTHORIZED);
    }
    let (_, child) = f.child(&agent.id).await;
    let successor =
        key_service::rotate_api_key(&f.db, &f.state.encryption_keys, &f.owner.id, &agent.id)
            .await
            .unwrap();
    f.get(&agent.full_key).await.refused(UNAUTHORIZED);
    f.get(&child).await.refused(UNAUTHORIZED);
    f.get(&successor.full_key).await.identity(minimal(
        &f.owner.id,
        &successor.id,
        &["proxy"],
        false,
        &[],
    ));
    let owners = f.db.collection::<Document>(user::COLLECTION_NAME);
    let filter = doc! {"_id": &f.owner.id};
    owners
        .update_one(filter.clone(), doc! {"$set": {"is_active": false}})
        .await
        .unwrap();
    f.get(&successor.full_key).await.refused(UNAUTHORIZED);
    owners.delete_one(filter).await.unwrap();
    f.get(&successor.full_key).await.refused(UNAUTHORIZED);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_human_cookie_and_bearer_preserve_profile() {
    let f = Fixture::new().await;
    let (session, bearer) = f.assured_credentials().await;
    let legacy = f.account_profile().await;
    let body = legacy.json();
    assert_eq!(body["role"], "admin");
    assert_eq!(body["capabilities"]["manage_catalog"], true);
    assert!(body.get("credential_type").is_none());
    for credential in [Credential::Cookie(&session), Credential::Bearer(&bearer)] {
        for path in [ME, IDENTITY, OTHER_VIEW] {
            let reply = f.send(Method::GET, path, credential).await;
            assert_eq!(reply.status, legacy.status);
            assert_eq!(reply.headers, legacy.headers);
            assert_eq!(reply.bytes, legacy.bytes);
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_agent_limit_shares_parent_bucket() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    let (_, child) = f.child(&agent.id).await;
    for _ in 0..3 {
        assert_eq!(f.get(&agent.full_key).await.status, StatusCode::OK);
    }
    f.parent_update(
        &agent.id,
        doc! {"rate_limit_per_second": 1, "rate_limit_burst": 1},
    )
    .await;
    assert_eq!(f.get(&agent.full_key).await.status, StatusCode::OK);
    f.get(&child).await.refused(StatusCode::TOO_MANY_REQUESTS);
    f.db.drop().await.unwrap();
}

use super::*;
use crate::{
    crypto::jwt,
    models::{
        oauth_client::ScopeProvenance,
        user::{PlatformRole, UserType},
    },
    mw::auth::AuthMethod,
    services::{feature_flag_service as flags, oauth_client_service, role_service, token_service},
    test_utils::{connect_transaction_test_database, test_app_state, test_auth_user, test_user},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const CLIENT: &str = "nyxid-workspaces-web";
pub(super) const WS: &str = "wsp_00000000000000000000000000";
const ITEM: &str = "wrk_00000000000000000000000000";
const ASK: &str = "ask_00000000000000000000000000";

async fn client(state: &AppState, id: &str) -> AppResult<(OauthClient, Option<String>)> {
    oauth_client_service::create_client_with_id(
        &state.db,
        id,
        "Receiver",
        &["https://example.com/cb".into()],
        "confidential",
        "admin",
        "",
        "openid",
        ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
}

pub(super) async fn flag(state: &AppState, auth: &AuthUser, enabled: bool) {
    let user = auth.user_id.to_string();
    flags::set_platform_override(
        &state.db,
        flags::WORKSPACES_FLAG_KEY,
        &flags::FlagTarget::User(user.clone()),
        enabled,
        &user,
    )
    .await
    .unwrap();
}

async fn login(state: &AppState, admin: bool) -> AuthUser {
    let id = Uuid::new_v4().to_string();
    let mut account = test_user(&id, UserType::Person);
    if admin {
        role_service::seed_system_roles(&state.db).await.unwrap();
        let roles = role_service::get_platform_role_ids(&state.db)
            .await
            .unwrap();
        role_service::add_platform_role_id(&mut account.role_ids, PlatformRole::Admin, &roles);
        account.is_admin = true;
    }
    state
        .db
        .collection(user::COLLECTION_NAME)
        .insert_one(account)
        .await
        .unwrap();
    let session = token_service::create_session(&state.db, &id, None, None)
        .await
        .unwrap();
    let mut auth = test_auth_user(&id);
    auth.session_id = Some(session.session_id.parse().unwrap());
    auth
}

pub(super) async fn fixture(base: &str) -> (AppState, AuthUser) {
    let db = connect_transaction_test_database("assistant_workspaces").await;
    let mut state = test_app_state(db);
    state.shutdown = Default::default();
    state.workspaces = Config::new(base, CLIENT.into(), "receiver".into());
    let auth = login(&state, true).await;
    flag(&state, &auth, true).await;
    (state, auth)
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

async fn inspection(app: &Router, caller: &str, secret: &str, token: &str) -> Response {
    app.clone().oneshot(Request::post("/oauth/introspect")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!("client_id={caller}&client_secret={secret}&token={token}&token_type_hint=access_token"))).unwrap()).await.unwrap()
}

async fn inspect(app: &Router, caller: &str, secret: &str, token: &str) -> Value {
    let response = inspection(app, caller, secret, token).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

#[tokio::test]
async fn drain_returns_unavailable_for_new_reads_and_writes_without_contacting_the_receiver() {
    use crate::handlers::assistant_workspaces::{change, read};
    use axum::{
        Json,
        extract::{Query, State},
    };

    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    state.shutdown.begin_drain();
    let query = serde_json::from_value(json!({"view":"identity","workspace":WS})).unwrap();
    let request = serde_json::from_value(json!({
        "workspace":WS, "key":Uuid::new_v4(),
        "action":{"kind":"comment","item":ITEM,"text":"ok"}
    }))
    .unwrap();
    for response in [
        read(State(state.clone()), auth.clone(), Ok(Query(query))).await,
        change(State(state), auth, Ok(Json(request))).await,
    ] {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body(response).await, json!({"error":"unavailable"}));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn drain_returns_503_for_valid_profile_introspection_without_reporting_inactive() {
    let (state, auth) = fixture("https://example.invalid").await;
    let secret = client(&state, "receiver").await.unwrap().1.unwrap();
    let other = client(&state, "another").await.unwrap().1.unwrap();
    let token = Person::authenticated(&auth)
        .unwrap()
        .mint(&state)
        .await
        .unwrap();
    let app = crate::routes::build_router_with_state(state.clone())
        .0
        .with_state(state.clone());
    assert_eq!(
        inspect(&app, "receiver", &secret, &token).await["active"],
        true
    );
    state.shutdown.begin_drain();
    let response = inspection(&app, "receiver", &secret, &token).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(
        to_bytes(response.into_body(), 1024)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        inspect(&app, "another", &other, &token).await,
        json!({"active":false})
    );
    flag(&state, &auth, false).await;
    assert_eq!(
        inspect(&app, "receiver", &secret, &token).await,
        json!({"active":false})
    );
    let mine = serde_json::from_value(json!({"view":"mine"})).unwrap();
    let person = Person::authenticated(&auth).unwrap();
    assert_eq!(
        operations::read(&state, person, mine).await,
        Err(operations::Error::Refused)
    );
}

#[test]
fn only_live_first_party_credential_kinds_can_enter() {
    let mut auth = test_auth_user(&Uuid::new_v4().to_string());
    assert!(Person::authenticated(&auth).is_err());
    auth.session_id = Some(Uuid::new_v4());
    for kind in [
        AuthMethod::ApiKey,
        AuthMethod::ServiceAccount,
        AuthMethod::Delegated,
        AuthMethod::Relay,
    ] {
        auth.auth_method = kind;
        assert!(Person::authenticated(&auth).is_err());
    }
    auth.auth_method = AuthMethod::AccessToken;
    auth.oauth_client_id = Some("client".into());
    assert!(Person::authenticated(&auth).is_err());
    auth.oauth_client_id = None;
    assert!(Person::authenticated(&auth).is_ok());
    auth.acting_client_id = Some("actor".into());
    assert!(Person::authenticated(&auth).is_err());
}

#[tokio::test]
async fn live_admin_token_has_no_operator_authority_and_no_consent_or_refresh() {
    let (state, auth) = fixture("https://example.invalid").await;
    let (_, secret) = client(&state, "receiver").await.unwrap();
    let secret = secret.unwrap();
    let (_, other) = client(&state, "another").await.unwrap();
    let app = crate::routes::build_router_with_state(state.clone())
        .0
        .with_state(state.clone());
    let person = Person::authenticated(&auth).unwrap();
    let token = person.mint(&state).await.unwrap();
    let decoded = jsonwebtoken::decode::<Value>(&token, &state.jwt_keys.decoding, &{
        let mut p = Validation::new(Algorithm::RS256);
        p.set_audience(&[state.config.jwt_audience()]);
        p
    })
    .unwrap();
    assert_eq!(decoded.header.typ.as_deref(), Some(TOKEN_TYPE));
    let c = decoded.claims;
    assert_eq!(c.as_object().unwrap().len(), 11);
    assert_eq!(c["name"], "Test User");
    assert_eq!(c["aud"], state.config.jwt_audience());
    assert_eq!(c["purpose"], PURPOSE);
    assert_eq!(c["sid"], person.sid.to_string());
    assert_eq!(
        c["exp"].as_i64().unwrap() - c["iat"].as_i64().unwrap(),
        LIFETIME
    );
    assert!(c.get("scope").is_none());
    let normal = jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &person.user,
        "openid",
        Some(&jwt::RbacClaimData {
            roles: None,
            groups: None,
            permissions: None,
            sid: Some(person.sid.to_string()),
        }),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let standard = inspect(&app, "receiver", &secret, &normal).await;
    assert_eq!(standard["active"], true);
    assert_eq!(standard["scope"], "openid");
    assert!(!standard["roles"].as_array().unwrap().is_empty());
    assert!(standard["permissions"].is_array());
    assert!(standard["groups"].is_array());
    let active = inspect(&app, "receiver", &secret, &token).await;
    assert_eq!(
        active,
        json!({"active":true, "client_id":CLIENT, "token_type":"access", "sub":person.user, "iat":c["iat"], "exp":c["exp"]})
    );
    let inactive = json!({"active":false});
    assert_eq!(
        inspect(&app, "another", &other.unwrap(), &token).await,
        inactive
    );
    assert_eq!(inspect(&app, "receiver", "wrong", &token).await, inactive);
    let mut off = state.clone();
    off.workspaces = None;
    assert!(person.mint(&off).await.is_err());
    assert_eq!(
        inspect(
            &crate::routes::build_router().0.with_state(off),
            "receiver",
            &secret,
            &token
        )
        .await,
        inactive
    );
    flag(&state, &auth, false).await;
    assert_eq!(inspect(&app, "receiver", &secret, &token).await, inactive);
    flag(&state, &auth, true).await;
    for enabled in [false, true] {
        state
            .db
            .collection::<bson::Document>(user::COLLECTION_NAME)
            .update_one(
                doc! {"_id":person.user.to_string()},
                doc! {"$set":{"is_active":enabled}},
            )
            .await
            .unwrap();
        assert_eq!(
            inspect(&app, "receiver", &secret, &token).await["active"],
            enabled
        );
    }
    let sessions = state
        .db
        .collection::<bson::Document>(session::COLLECTION_NAME);
    let sid = person.sid.to_string();
    for revoked in [true, false] {
        sessions
            .update_one(doc! {"_id":&sid}, doc! {"$set":{"revoked":revoked}})
            .await
            .unwrap();
        assert_eq!(
            inspect(&app, "receiver", &secret, &token).await["active"],
            !revoked
        );
    }
    token_service::revoke_session(
        &state.db,
        &sid,
        token_service::RevocationReason::Logout,
        None,
    )
    .await
    .unwrap();
    assert_eq!(inspect(&app, "receiver", &secret, &token).await, inactive);
    assert!(person.mint(&state).await.is_err());
    assert_eq!(
        state
            .db
            .collection::<bson::Document>(crate::models::refresh_token::COLLECTION_NAME)
            .count_documents(doc! {"client_id":CLIENT})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn ordinary_decoders_routes_and_grants_reject_workspaces() {
    let (state, auth) = fixture("https://example.invalid").await;
    let token = Person::authenticated(&auth)
        .unwrap()
        .mint(&state)
        .await
        .unwrap();
    let mut old = Validation::new(Algorithm::RS256);
    old.set_audience(&[state.config.jwt_audience()]);
    old.set_issuer(&[&state.config.jwt_issuer]);
    let error =
        jsonwebtoken::decode::<jwt::Claims>(&token, &state.jwt_keys.decoding, &old).unwrap_err();
    assert!(error.to_string().contains("scope"));
    assert!(jwt::verify_token(&state.jwt_keys, &state.config, &token).is_err());
    assert!(client(&state, CLIENT).await.is_err());
    assert!(
        crate::services::oauth_service::issue_oauth_refresh_token(
            &state.db,
            &state.config,
            &state.jwt_keys,
            CLIENT,
            &auth.user_id.to_string(),
            "openid",
            &[],
            &[],
            false,
            None
        )
        .await
        .is_err()
    );
    let issue = |id| {
        jwt::generate_oauth_access_token(
            &state.jwt_keys,
            &state.config,
            &auth.user_id,
            "openid",
            None,
            None,
            None,
            None,
            None,
            id,
        )
    };
    assert!(issue(CLIENT).is_err());
    let ordinary = issue("normal-client").unwrap();
    assert_eq!(
        jwt::verify_token(&state.jwt_keys, &state.config, &ordinary)
            .unwrap()
            .scope,
        "openid"
    );
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    let public = public.with_state(state.clone());
    let private = private.with_state(state.clone());
    for (router, uri) in [
        (&public, "/oauth/userinfo"),
        (&private, "/api/v1/users/me"),
        (&private, "/api/v1/proxy/example"),
        (&private, "/mcp"),
    ] {
        let result = router
            .clone()
            .oneshot(
                Request::get(uri)
                    .header("authorization", format!("Bearer {}", token.as_str()))
                    .header("accept", "text/event-stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            matches!(result.status().as_u16(), 401 | 403),
            "{uri} {}",
            result.status()
        );
    }
    let authorize = format!(
        "/oauth/authorize?response_type=code&client_id={CLIENT}&redirect_uri=https%3A%2F%2Fexample.com%2Fcb"
    );
    let denied = public
        .clone()
        .oneshot(
            Request::get(authorize)
                .header("accept", "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(denied.status().is_client_error());
    let register = public
        .clone()
        .oneshot(
            Request::post("/oauth/register")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"client_id":CLIENT,"redirect_uris":["https://example.com/cb"]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(register.status().is_client_error());
    let (_, secret) = client(&state, "exchange").await.unwrap();
    for form in [
        format!("grant_type=authorization_code&client_id={CLIENT}&code=x"),
        format!("grant_type=refresh_token&client_id={CLIENT}&refresh_token=x"),
        format!("grant_type=client_credentials&client_id={CLIENT}&client_secret=x"),
        format!(
            "grant_type=urn:ietf:params:oauth:grant-type:token-exchange&client_id=exchange&client_secret={}&subject_token={}&subject_token_type=urn:ietf:params:oauth:token-type:access_token",
            secret.unwrap(),
            token.as_str()
        ),
    ] {
        let response = public
            .clone()
            .oneshot(
                Request::post("/oauth/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_client_error(), "{}", response.status());
        assert!(!body(response).await.to_string().contains(token.as_str()));
    }
}

#[tokio::test]
async fn flag_session_and_ids_gate_every_request() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let other = login(&state, false).await;
    let mut fake = auth.clone();
    fake.session_id = other.session_id;
    assert!(
        Person::authenticated(&fake)
            .unwrap()
            .mint(&state)
            .await
            .is_err()
    );
    let mine = || serde_json::from_value(json!({"view":"mine"})).unwrap();
    flag(&state, &auth, false).await;
    assert_eq!(
        operations::read(&state, person, mine()).await,
        Err(operations::Error::Refused)
    );
    for bad in ["..", "x/y", "wsp_%2f", "?", "#"] {
        assert!(
            serde_json::from_value::<operations::Read>(json!({"view":"work","workspace":bad}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<operations::Read>(
                json!({"view":"item","workspace":WS,"item":bad})
            )
            .is_err()
        );
        assert!(serde_json::from_value::<operations::Change>(json!({"workspace":WS,"key":Uuid::new_v4(),"action":{"kind":"answer","ask":bad,"text":"x"}})).is_err());
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    flag(&state, &auth, true).await;
    flag(&state, &other, true).await;
    assert!(
        serde_json::from_value::<operations::Read>(json!({"view":"mine","subject":other.user_id}))
            .is_err()
    );
    Mock::given(path("/v1/me"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"subject":person.user,"memberships":[]})),
        )
        .mount(&server)
        .await;
    let identity = || serde_json::from_value(json!({"view":"identity","workspace":WS})).unwrap();
    assert_eq!(
        operations::read(&state, person, identity()).await.unwrap(),
        Value::Null
    );
    assert_eq!(
        operations::read(&state, Person::authenticated(&other).unwrap(), identity()).await,
        Err(operations::Error::Refused)
    );
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].headers["authorization"] != calls[1].headers["authorization"]);
    let header = person.bearer(&state).await.unwrap();
    assert!(header.is_sensitive());
    assert!(!format!("{header:?}").contains("Bearer"));
}

#[tokio::test]
async fn changes_use_only_declared_paths_and_keep_the_action_key() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let base = format!("/v1/workspaces/{WS}");
    for (kind, suffix, code, fields) in [
        (
            "create",
            "work-items".to_string(),
            201,
            json!({"title":"one","goal":"two"}),
        ),
        (
            "comment",
            format!("work-items/{ITEM}/comments"),
            201,
            json!({"item":ITEM,"text":"two"}),
        ),
        (
            "cancel",
            format!("work-items/{ITEM}/close"),
            200,
            json!({"item":ITEM,"reason":"done"}),
        ),
        (
            "review",
            format!("asks/{ASK}/answer"),
            200,
            json!({"ask":ASK,"approve":false,"feedback":"more"}),
        ),
        (
            "answer",
            format!("asks/{ASK}/answer"),
            200,
            json!({"ask":ASK,"text":"yes"}),
        ),
    ] {
        let mut action = fields;
        action["kind"] = json!(kind);
        let key = Uuid::new_v4();
        Mock::given(method("POST"))
            .and(path(format!("{base}/{suffix}")))
            .respond_with(
                ResponseTemplate::new(code).set_body_json(json!({"id":ITEM, "secret":"redacted"})),
            )
            .mount(&server)
            .await;
        for _ in 0..2 {
            let change =
                serde_json::from_value(json!({"workspace":WS,"key":key,"action":action})).unwrap();
            let result = operations::change(&state, person, change).await.unwrap();
            assert!(result.get("secret").is_none());
            let calls = server.received_requests().await.unwrap();
            assert_eq!(
                calls.last().unwrap().headers["idempotency-key"],
                key.to_string()
            );
        }
    }
}

#[tokio::test]
async fn receiver_failures_are_distinct_and_never_forward_private_details() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    for (status, key) in [
        (403, "refused"),
        (404, "missing"),
        (409, "conflict"),
        (412, "changed"),
        (429, "busy"),
        (503, "unavailable"),
    ] {
        server.reset().await;
        Mock::given(path("/v1/me"))
            .respond_with(|request: &wiremock::Request| {
                ResponseTemplate::new(403)
                    .set_body_string(request.headers["authorization"].to_str().unwrap())
            })
            .mount(&server)
            .await;
        if status != 403 {
            server.reset().await;
            Mock::given(path("/v1/me"))
                .respond_with(ResponseTemplate::new(status).set_body_string("private details"))
                .mount(&server)
                .await;
        }
        let response = crate::handlers::assistant_workspaces::read(
            axum::extract::State(state.clone()),
            auth.clone(),
            Ok(axum::extract::Query(
                serde_json::from_value(json!({"view":"identity","workspace":WS})).unwrap(),
            )),
        )
        .await;
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(body(response).await, json!({"error":key}));
    }
}

#[tokio::test]
async fn directory_uses_only_active_session_memberships_and_its_own_principal() {
    use crate::{
        models::{org_membership, service_account},
        services::{guild, service_account_service},
    };
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&server.uri()).await;
    let who = auth.user_id.to_string();
    let other = login(&state, false).await;
    flag(&state, &other, true).await;
    let (sa, _) = service_account_service::create_service_account(
        &state.db,
        "Directory",
        None,
        "openid",
        &[],
        None,
        &who,
    )
    .await
    .unwrap();
    let mut config = guild::configured();
    config.service_account_id = sa.client_id;
    let hash = crate::crypto::token::hash_token(config.service_account_secret.expose());
    state
        .db
        .collection::<bson::Document>(service_account::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&sa.id},
            doc! {"$set":{"client_secret_hash":hash}},
        )
        .await
        .unwrap();
    state.guild = Some(std::sync::Arc::new(config));

    let mut live = String::new();
    for (active, revoked) in [(true, false), (true, true), (false, false)] {
        let id = Uuid::new_v4().to_string();
        let mut org = test_user(&id, UserType::Org);
        org.is_active = active;
        state
            .db
            .collection(user::COLLECTION_NAME)
            .insert_one(org)
            .await
            .unwrap();
        state.db.collection(org_membership::COLLECTION_NAME).insert_one(doc!{
            "_id":Uuid::new_v4().to_string(), "org_user_id":&id,"member_user_id":&who,"role":"admin",
            "created_at":bson::DateTime::now(),"revoked_at":revoked.then(bson::DateTime::now)
        }).await.unwrap();
        if active && !revoked {
            live = id;
        }
    }
    let place = json!({"id":WS,"name":"Studio","state":"active","role":"viewer","entered":false,
        "owner":{"type":"organization","id":live}});
    for (user, ids, rows) in [
        (who.clone(), json!([live]), json!([place])),
        (other.user_id.to_string(), json!([]), json!([])),
    ] {
        let shutdown = state.shutdown.clone();
        Mock::given(method("POST"))
            .and(path("/v1/people/workspaces"))
            .and(wiremock::matchers::body_json(
                json!({"subject":user,"organization_ids":ids}),
            ))
            .respond_with(move |_: &wiremock::Request| {
                // Drain while the second lookup is in flight. Its final live
                // session check still runs and the admitted read can finish.
                if ids == json!([]) {
                    shutdown.begin_drain();
                }
                ResponseTemplate::new(200)
                    .set_body_json(json!({"workspaces":rows,"can_create_for":ids}))
            })
            .mount(&server)
            .await;
    }
    let mine = || serde_json::from_value(json!({"view":"mine"})).unwrap();
    let person = Person::authenticated(&auth).unwrap();
    flag(&state, &auth, false).await;
    assert_eq!(
        operations::read(&state, person, mine()).await,
        Err(operations::Error::Refused)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    flag(&state, &auth, true).await;
    let page = operations::read(&state, person, mine()).await.unwrap();
    assert_eq!(page["workspaces"], json!([place]));
    assert_eq!(
        page["can_create_for"],
        json!([{"id":live,"name":"Test Org"}])
    );
    let empty = operations::read(&state, Person::authenticated(&other).unwrap(), mine())
        .await
        .unwrap();
    assert_eq!(empty["workspaces"], json!([]));
    assert!(state.shutdown.is_draining());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let token = request.headers["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        let claims = jwt::verify_token(&state.jwt_keys, &state.config, token).unwrap();
        assert_eq!(claims.sub, sa.id);
        assert_eq!(claims.sa, Some(true));
    }
}

#[tokio::test]
async fn workspace_creation_and_settings_use_the_person_and_revision() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let org = Uuid::new_v4();
    for (workspace, kind, fields) in [
        (None, "new_workspace", json!({"key_prefix":"TEAM"})),
        (
            None,
            "new_workspace",
            json!({"key_prefix":"TEAM","organization":org,"access":"members"}),
        ),
        (
            Some(WS),
            "settings",
            json!({"revision":7,"access":"invite_only"}),
        ),
    ] {
        server.reset().await;
        let mut action = fields;
        action["kind"] = json!(kind);
        action["name"] = json!("Studio");
        let url = workspace
            .map(|id| format!("/v1/workspaces/{id}"))
            .unwrap_or_else(|| "/v1/workspaces".into());
        let (verb, status) = if workspace.is_some() {
            ("PATCH", 200)
        } else {
            ("POST", 201)
        };
        Mock::given(method(verb))
            .and(path(url))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"id":WS})))
            .mount(&server)
            .await;
        let key = Uuid::new_v4();
        let input =
            serde_json::from_value(json!({"key":key,"workspace":workspace,"action":action}))
                .unwrap();
        operations::change(&state, person, input).await.unwrap();
        let calls = server.received_requests().await.unwrap();
        let call = &calls[0];
        assert_eq!(call.headers["idempotency-key"], key.to_string());
        assert!(is_profile(
            &call.headers["authorization"].to_str().unwrap()[7..]
        ));
        let body: Value = call.body_json().unwrap();
        if workspace.is_some() {
            assert_eq!(call.headers["if-match"], r#""7""#);
            assert_eq!(
                body,
                json!({"name":"Studio","organization_access":"invite_only"})
            );
        } else if action.get("organization").is_some() {
            assert_eq!(body["organization_access"], "members");
            assert_eq!(body["owner"], json!({"type":"organization","id":org}));
        } else {
            assert_eq!(body["owner"], json!({"type":"person","id":auth.user_id}));
            assert!(body.get("organization_access").is_none());
        }
    }
}

#[tokio::test]
async fn successful_echo_and_error_detail_never_reach_the_page_logs_or_audit() {
    use futures::TryStreamExt;
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let log = Capture::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_env_filter("nyxid_server=trace,nyxid=trace,reqwest=debug")
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    for status in [200, 409] {
        server.reset().await;
        Mock::given(path(format!("/v1/workspaces/{WS}")))
            .respond_with(move |request: &wiremock::Request|{
                let echo=request.headers["authorization"].to_str().unwrap();
                ResponseTemplate::new(status).set_body_json(json!({
                    "id":WS,"name":echo,"revision":1,"state":"active","owner":{"type":"person","id":"example"},
                    "code":"already_answered","detail":echo
                }))
            }).mount(&server).await;
        let response = crate::handlers::assistant_workspaces::read(
            axum::extract::State(state.clone()),
            auth.clone(),
            Ok(axum::extract::Query(
                serde_json::from_value(json!({"view":"workspace","workspace":WS})).unwrap(),
            )),
        )
        .await;
        assert_eq!(
            body(response).await,
            if status == 200 {
                json!({"error":"unavailable"})
            } else {
                json!({"error":"already_answered"})
            }
        );
        let calls = server.received_requests().await.unwrap();
        let token = &calls[0].headers["authorization"].to_str().unwrap()[7..];
        let audit: Vec<_> = state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&log.0.lock().unwrap()).contains(token));
        assert!(audit.iter().all(|doc| !doc.to_string().contains(token)));
    }
}

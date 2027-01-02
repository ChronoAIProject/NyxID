mod guidance;
mod workflows;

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

pub(super) async fn client(state: &AppState, id: &str) -> AppResult<(OauthClient, Option<String>)> {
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
        None,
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

pub(super) async fn login(state: &AppState, admin: bool) -> AuthUser {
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

pub(super) async fn inspect(app: &Router, caller: &str, secret: &str, token: &str) -> Value {
    let response = inspection(app, caller, secret, token).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

fn workspace_policy()
-> axum::Extension<crate::services::billing::route_inventory::BillingRoutePolicy> {
    axum::Extension(
        crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("Workspace test"),
    )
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
        change(workspace_policy(), State(state), auth, Ok(Json(request))).await,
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
        json!({"active":true, "client_id":CLIENT, "name":"Test User", "token_type":"access", "sub":person.user, "iat":c["iat"], "exp":c["exp"]})
    );
    let inactive = json!({"active":false});
    assert_eq!(
        inspect(&app, "another", &other.unwrap(), &token).await,
        inactive
    );
    let refused = inspection(&app, "receiver", "wrong", &token).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body(refused).await, json!({"error":"invalid_client"}));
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
async fn a_read_after_503_returns_the_second_answer_to_the_page() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    for reply in [
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_json(json!({
            "subject":auth.user_id,
            "memberships":[{"workspace_id":WS,"member_id":MEMBER,"role":"member"}]
        })),
    ] {
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(reply)
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    let response = crate::handlers::assistant_workspaces::read(
        axum::extract::State(state.clone()),
        auth,
        Ok(axum::extract::Query(
            serde_json::from_value(json!({"view":"identity","workspace":WS})).unwrap(),
        )),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, json!(MEMBER));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    state.db.drop().await.unwrap();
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
    config.url = server.uri().parse().unwrap();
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
                    .set_body_json(json!({"workspaces":rows,"can_create_for":ids,"partial":!rows.as_array().unwrap().is_empty()}))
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
    assert_eq!(page["partial"], true);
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
async fn unknown_organization_access_is_readable_but_cannot_be_sent() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    Mock::given(path(format!("/v1/workspaces/{WS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":WS,"name":"Studio","state":"active","revision":3,
            "owner":{"type":"organization","id":"example"},"organization_access":"future_access"
        })))
        .mount(&server)
        .await;
    let read = serde_json::from_value(json!({"workspace":WS,"view":"workspace"})).unwrap();
    let info = operations::read(&state, person, read).await.unwrap();
    assert_eq!(info["organization_access"], "unknown");
    assert_eq!(info["name"], "Studio");
    assert!(
        serde_json::from_value::<operations::Change>(
            json!({"workspace":WS,"key":Uuid::new_v4(),"action":{"kind":"settings",
        "name":"Studio","revision":3,"access":"unknown"}})
        )
        .is_err()
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn unknown_period_limits_do_not_hide_other_meters() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let mut limits = vec![
        json!({"reason":"runs_per_day","period_seconds":86400,"limit":12,"used":8,"used_up":false}),
    ];
    for size in [2, 7] {
        server.reset().await;
        limits.resize(
            size,
            json!({"reason":"future_metric","period_seconds":60,"limit":5,"used":5,"used_up":true}),
        );
        Mock::given(path(format!("/v1/workspaces/{WS}/period-use")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"limits":limits,"used_up":true})),
            )
            .mount(&server)
            .await;
        let read = serde_json::from_value(json!({"workspace":WS,"view":"period_use"})).unwrap();
        let info = operations::read(&state, person, read).await.unwrap();
        assert_eq!(info["limits"][0]["left"], "4");
        assert_eq!(info["limits"][1]["metric"], "unknown");
        assert_eq!(info["used_up"], true);
    }
    state.db.drop().await.unwrap();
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
        (Some(WS), "settings", json!({"revision":7,"starts":300})),
        (Some(WS), "settings", json!({"revision":7,"starts":12})),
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
        if workspace.is_none() {
            assert_eq!(
                body["limits"],
                json!({"period_seconds":86400,"max_runs_per_period":200,"max_depth":6})
            );
        }
        if action.get("starts").is_some() {
            assert_eq!(call.headers["if-match"], r#""7""#);
            assert_eq!(
                body,
                json!({"name":"Studio","limits":{"max_runs_per_period":action["starts"]}})
            );
        } else if workspace.is_some() {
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
async fn workspace_split_limits_preserve_explicit_values_and_default_missing_ones() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for (limits, depth, children) in [
        (None, 4, 20),
        (Some(json!({"max_depth":7})), 7, 20),
        (Some(json!({"max_depth":0,"max_children":101})), 0, 101),
    ] {
        let mut place = json!({"id":WS,"name":"Studio","state":"active","revision":7,
            "owner":{"type":"person","id":auth.user_id}});
        if let Some(limits) = limits {
            place["limits"] = limits;
        }
        server.reset().await;
        Mock::given(path(format!("/v1/workspaces/{WS}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(place))
            .mount(&server)
            .await;
        let read = serde_json::from_value(json!({"workspace":WS,"view":"workspace"})).unwrap();
        let info = operations::read(&state, person, read).await.unwrap();
        assert_eq!(info["limits"]["max_depth"], depth);
        assert_eq!(info["limits"]["max_children"], children);
        assert_eq!(
            info["agent_limits"],
            json!({"max_depth":6,"max_children":20})
        );
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_split_limits_patch_only_valid_changes_at_the_seen_revision() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/workspaces/{WS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    for (fields, valid) in [
        (json!({"max_depth":10,"max_children":100}), true),
        (json!({"max_depth":1}), true),
        (json!({"max_children":1}), true),
        (json!({"max_depth":0}), false),
        (json!({"max_depth":11}), false),
        (json!({"max_children":0}), false),
        (json!({"max_children":101}), false),
    ] {
        let mut action = json!({"kind":"settings","revision":7,"name":"Studio"});
        action
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let result =
            operations::change(&state, person, request_change(action, Uuid::new_v4())).await;
        if !valid {
            assert_eq!(result, Err(operations::Error::Invalid));
            continue;
        }
        result.unwrap();
        let calls = server.received_requests().await.unwrap();
        let write = calls.last().unwrap();
        assert_eq!(write.headers["if-match"], r#""7""#);
        assert_eq!(
            write.body_json::<Value>().unwrap(),
            json!({"name":"Studio","limits":fields})
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_coordinator_change_registers_this_workspaces_agents_again() {
    use crate::{models::guild_share, services::guild};
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&server.uri()).await;
    let config = guild::configured();
    let runtime = config.runtime_id.clone();
    state.guild = Some(std::sync::Arc::new(config));
    let person = Person::authenticated(&auth).unwrap();
    let shares = state
        .db
        .collection::<bson::Document>(guild_share::COLLECTION_NAME);
    let other = "wsp_00000000000000000000000009";
    for (changed, status, retry, marked) in [
        (false, 200, None, false),
        (true, 200, None, true),
        // The reply can be lost after Guild saved the change.
        (true, 503, None, true),
        (true, 503, Some("2"), true),
        (true, 403, None, false),
        (true, 404, None, false),
        (true, 412, None, false),
        (true, 429, Some("2"), false),
    ] {
        server.reset().await;
        let mut reply = ResponseTemplate::new(status).set_body_json(json!({}));
        if let Some(wait) = retry {
            reply = reply.insert_header("retry-after", wait);
        }
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/workspaces/{WS}")))
            .respond_with(reply)
            .mount(&server)
            .await;
        shares.delete_many(doc! {}).await.unwrap();
        shares
            .insert_many([
                doc! {"_id":"here","runtime_id":&runtime,"workspace_id":WS,"organization":null,
                "desired":true,"status":"active","due_at":null,"sync_revision":4_i64},
                doc! {"_id":"elsewhere","runtime_id":&runtime,"workspace_id":other,"organization":null,
                "desired":true,"status":"active","due_at":null,"sync_revision":4_i64},
            ])
            .await
            .unwrap();
        let mut action = json!({"kind":"settings","revision":7,"name":"Studio"});
        if changed {
            action["coordinator"] = json!({"action":"remove"});
        }
        let result =
            operations::change(&state, person, request_change(action, Uuid::new_v4())).await;
        assert_eq!(result.is_ok(), status == 200);
        for (id, marked) in [("here", marked), ("elsewhere", false)] {
            let row = shares.find_one(doc! {"_id":id}).await.unwrap().unwrap();
            assert_eq!(row.get_datetime("due_at").is_ok(), marked, "{id} {status}");
            assert_eq!(row.get_i64("sync_revision"), Ok(4 + i64::from(marked)));
            // The agent keeps working until it is registered again.
            assert_eq!(row.get_str("status"), Ok("active"));
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn spending_changes_preserve_other_limits_and_only_apply_to_credit_workspaces() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for (unit, role, revision, want) in [
        ("USD", "owner", 7, Err(operations::Error::Invalid)),
        ("credit", "member", 7, Err(operations::Error::Refused)),
        ("credit", "admin", 8, Err(operations::Error::Changed)),
        ("credit", "owner", 7, Ok(json!({"ok":true}))),
    ] {
        server.reset().await;
        let url = format!("/v1/workspaces/{WS}");
        let me = json!({"subject":auth.user_id,"person_present":true,"memberships":[{
            "member_id":"mem_00000000000000000000000000","workspace_id":WS,"role":role}]});
        let place = json!({"id":WS,"name":"Studio","state":"active",
            "owner":{"type":"person","id":auth.user_id},"spend_unit":unit,
            "limits":{"period_seconds":3600},"revision":revision});
        for (route, response) in [("/v1/me", me), (url.as_str(), place)] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(response))
                .mount(&server)
                .await;
        }
        Mock::given(method("PATCH"))
            .and(path(url))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        let change = request_change(
            json!({"kind":"settings","name":"Studio","revision":7,"goal_credits":"12.010001"}),
            Uuid::new_v4(),
        );
        let result = operations::change(&state, person, change).await;
        assert_eq!(result, want);
        let calls = server.received_requests().await.unwrap();
        let write = calls.iter().find(|r| r.method == "PATCH");
        assert_eq!(write.is_some(), want.is_ok());
        if let Some(write) = write {
            assert_eq!(write.headers["if-match"], r#""7""#);
            assert_eq!(
                write.body_json::<Value>().unwrap(),
                json!({"name":"Studio","limits":{"max_spend_micros_per_root":12010001}})
            );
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
    let invitation_secret = "k".repeat(43);
    for status in [200, 409] {
        server.reset().await;
        Mock::given(method("POST")).respond_with(
            ResponseTemplate::new(status).set_body_json(json!({
            "workspace_name": invitation_secret,"role":"member","expires_at":"2026-12-30T03:00:00Z",
            "detail":invitation_secret
        }))).mount(&server).await;
        let response = crate::handlers::assistant_workspaces::change(
            workspace_policy(),
            axum::extract::State(state.clone()),
            auth.clone(),
            Ok(axum::Json(request_change(
                json!({"kind":"preview_invitation", "invitation":LINK,"token":invitation_secret}),
                Uuid::new_v4(),
            ))),
        )
        .await;
        assert!(response.status().is_client_error() || response.status().is_server_error());
        assert!(
            !body(response)
                .await
                .to_string()
                .contains(&invitation_secret)
        );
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
        assert!(!String::from_utf8_lossy(&log.0.lock().unwrap()).contains(&invitation_secret));
        assert!(
            audit
                .iter()
                .all(|doc| !doc.to_string().contains(&invitation_secret))
        );
    }
}

const DEP: &str = "dep_00000000000000000000000000";
const MEMBER: &str = "mem_00000000000000000000000000";
const AGENT: &str = "agt_00000000000000000000000000";
const LINK: &str = "inv_00000000000000000000000000";

fn request_change(action: Value, key: Uuid) -> operations::Change {
    serde_json::from_value(json!({"workspace":WS,"key":key,"action":action})).unwrap()
}

#[tokio::test]
async fn workspace_question_link_reads_only_the_requested_ask_on_its_item() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/asks/{ASK}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ASK,"work_item_id":ITEM,"from":{"type":"agent","id":AGENT},
            "to":{"type":"member","id":MEMBER},"state":"open",
            "body":{"kind":"question","text":"Proceed?","choices":[]}
        })))
        .mount(&server)
        .await;
    for item in [Some(ITEM), Some("wrk_00000000000000000000000002"), None] {
        let read = serde_json::from_value(
            json!({"view":"questions","workspace":WS,"item":item,"ask":ASK}),
        )
        .unwrap();
        let result = operations::read(&state, person, read).await;
        if item == Some(ITEM) {
            assert_eq!(result.unwrap()["items"][0]["body"]["text"], "Proceed?");
        } else {
            assert!(result.is_err());
        }
    }
    server.reset().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/asks/{ASK}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ASK,"from":{"type":"agent","id":AGENT},
            "to":{"type":"member","id":MEMBER},"state":"open",
            "body":{"kind":"question","text":"Proceed?","choices":[]}
        })))
        .mount(&server)
        .await;
    for item in [Some(ITEM), None] {
        let read = serde_json::from_value(
            json!({"view":"questions","workspace":WS,"item":item,"ask":ASK}),
        )
        .unwrap();
        assert_eq!(
            operations::read(&state, person, read).await.is_ok(),
            item.is_none()
        );
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn reads_a_routing_answer_naming_a_department() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let agent = json!({"type":"agent","id":AGENT});
    let assignee = json!({"type":"department","id":DEP});
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/asks")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[{
            "id":ASK, "from":agent, "to":agent, "state":"answered",
            "body":{"kind":"routing"}, "answer":{"kind":"routing","assignee":assignee}
        }]})))
        .mount(&server)
        .await;
    let read =
        serde_json::from_value(json!({"view":"questions","workspace":WS,"item":ITEM})).unwrap();
    let result = operations::read(&state, person, read).await.unwrap();
    assert_eq!(result["items"][0]["answer"]["assignee"], assignee);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn planning_and_ask_answers_use_the_person_and_exact_wire_shape() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let agent = json!({"type":"agent","id":AGENT});
    let department = json!({"type":"department","id":DEP});
    let answer = format!("asks/{ASK}/answer");
    for (action, suffix, expected) in [
        (
            json!({"kind":"assign","item":ITEM,"assignee":DEP}),
            format!("work-items/{ITEM}/assign"),
            json!({"assignee":department,"note":""}),
        ),
        (
            json!({"kind":"decide","ask":ASK,"choice":"reassign","assignee":DEP}),
            answer.clone(),
            json!({"answer":{"kind":"decision","choice":"reassign","assignee":department,"note":""}}),
        ),
        (
            json!({"kind":"assign","item":ITEM,"assignee":AGENT}),
            format!("work-items/{ITEM}/assign"),
            json!({"assignee":agent,"note":""}),
        ),
        (
            json!({"kind":"start","item":ITEM}),
            format!("work-items/{ITEM}/start"),
            Value::Null,
        ),
        (
            json!({"kind":"route","ask":ASK,"assignee":AGENT}),
            answer.clone(),
            json!({"answer":{"kind":"routing","assignee":agent,"note":""}}),
        ),
        (
            json!({"kind":"decide","ask":ASK,"choice":"continue"}),
            answer.clone(),
            json!({"answer":{"kind":"decision","choice":"continue","note":""}}),
        ),
        (
            json!({"kind":"decide","ask":ASK,"choice":"reassign","assignee":AGENT}),
            answer,
            json!({"answer":{"kind":"decision","choice":"reassign","assignee":agent,"note":""}}),
        ),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/workspaces/{WS}/{suffix}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"private":"ignored"})))
            .mount(&server)
            .await;
        let key = Uuid::new_v4();
        let response = operations::change(&state, person, request_change(action, key))
            .await
            .unwrap();
        assert_eq!(response, json!({"ok":true}));
        let requests = server.received_requests().await.unwrap();
        let sent = &requests[0];
        assert_eq!(sent.headers["idempotency-key"], key.to_string());
        assert!(is_profile(
            &sent.headers["authorization"].to_str().unwrap()[7..]
        ));
        if expected.is_null() {
            assert!(sent.body.is_empty());
        } else {
            assert_eq!(sent.body_json::<Value>().unwrap(), expected);
        }
    }
    server.reset().await;
    for action in [
        json!({"kind":"decide","ask":ASK,"choice":"reassign"}),
        json!({"kind":"decide","ask":ASK,"choice":"cancel","assignee":AGENT}),
        json!({"kind":"decide","ask":ASK,"choice":"bad"}),
    ] {
        assert_eq!(
            operations::change(&state, person, request_change(action, Uuid::new_v4())).await,
            Err(operations::Error::Invalid)
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn invitation_lifecycle_keeps_secrets_out_of_paths_and_projects_only_public_fields() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let url = format!("/v1/workspaces/{WS}/invitations");
    let token = "m".repeat(43);
    let expires = "2026-12-30T03:00:00Z";
    let link = json!({"id":LINK, "role":"member", "expires_at":expires});
    let mut raw = link.clone();
    raw["extra"] = json!(token);
    let preview =
        json!({"workspace_name":"North","role":"member","expires_at":expires,"current_role":null});
    let key = Uuid::new_v4();
    for (verb, suffix, status, result) in [
        (
            "POST",
            "".into(),
            201,
            json!({"invitation":raw,"token":token}),
        ),
        ("GET", "".into(), 200, json!({"items":[raw]})),
        ("POST", format!("/{LINK}/preview"), 200, preview.clone()),
        (
            "POST",
            format!("/{LINK}/accept"),
            200,
            json!({"secret":token}),
        ),
        ("DELETE", format!("/{LINK}"), 204, Value::Null),
    ] {
        let response = ResponseTemplate::new(status);
        Mock::given(method(verb))
            .and(path(format!("{url}{suffix}")))
            .respond_with(if status == 204 {
                response
            } else {
                response.set_body_json(result)
            })
            .mount(&server)
            .await;
    }
    let response = crate::handlers::assistant_workspaces::change(
        workspace_policy(),
        axum::extract::State(state.clone()),
        auth.clone(),
        Ok(axum::Json(request_change(
            json!({"kind":"create_invitation","role":"member"}),
            key,
        ))),
    )
    .await;
    assert_eq!(response.headers()["cache-control"], "no-store");
    let created = body(response).await;
    assert_eq!(created["invitation"], link);
    assert!(created["token"] == token);
    let list = serde_json::from_value(json!({"workspace":WS,"view":"invitations"})).unwrap();
    let page = operations::read(&state, person, list).await.unwrap();
    assert_eq!(page["items"], json!([link]));
    for (action, expected) in [
        (
            json!({"kind":"preview_invitation","invitation":LINK,"token":token}),
            preview,
        ),
        (
            json!({"kind":"accept_invitation","invitation":LINK,"token":token}),
            json!({"ok":true}),
        ),
        (
            json!({"kind":"revoke_invitation","invitation":LINK}),
            json!({"ok":true}),
        ),
    ] {
        let result = operations::change(&state, person, request_change(action, key))
            .await
            .unwrap();
        assert_eq!(result, expected);
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 5);
    for (n, req) in requests.iter().enumerate() {
        assert!(!req.url.as_str().contains(&token));
        assert!(is_profile(
            &req.headers["authorization"].to_str().unwrap()[7..]
        ));
        assert_eq!(
            req.headers.contains_key("idempotency-key"),
            matches!(n, 0 | 3)
        );
        if matches!(n, 2 | 3) {
            assert!(req.body_json::<Value>().unwrap() == json!({"token":token}));
        }
    }
    for id in ["inv_bad", "inv_../other", "inv_%2f", WS] {
        assert!(serde_json::from_value::<operations::Change>(json!({"workspace":WS,"key":key,"action":{"kind":"revoke_invitation","invitation":id}})).is_err());
    }
    for action in [
        json!({"kind":"create_invitation","role":"owner"}),
        json!({"kind":"accept_invitation","token":"bad","invitation":LINK}),
    ] {
        assert_eq!(
            operations::change(&state, person, request_change(action, key)).await,
            Err(operations::Error::Invalid)
        );
    }
    flag(&state, &auth, false).await;
    assert_eq!(
        operations::change(
            &state,
            person,
            request_change(
                json!({"kind":"accept_invitation","token":token,"invitation":LINK}),
                key
            )
        )
        .await,
        Err(operations::Error::Refused)
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
}

#[tokio::test]
async fn planning_facts_are_loaded_from_the_item_not_from_user_input_or_extra_fields() {
    const PARENT: &str = "wrk_00000000000000000000000001";
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let read =
        || serde_json::from_value(json!({"workspace":WS,"view":"item","item":ITEM})).unwrap();
    let leader = json!({"type":"agent","id":AGENT});
    for (status, open) in [
        ("completed", false),
        ("working", true),
        ("future_status", true),
        ("new_final", false),
        ("failed", false),
        ("rejected", false),
        ("canceled", false),
    ] {
        server.reset().await;
        for (suffix, body) in [
            (
                format!("work-items/{ITEM}"),
                json!({"id":ITEM,"key":"EX-4","title":"Work","goal":"Goal","status":"failed",
                "originator":MEMBER,"department_id":DEP,"parent_id":PARENT,"holds":[],"blocked_by":[],"acceptance_criteria":[],
                "parent_open":!open,"leader":null}),
            ),
            (
                format!("departments/{DEP}"),
                json!({"leader":leader,"state":"active","instructions":"private"}),
            ),
            (
                format!("work-items/{PARENT}"),
                json!({"status":status,"goal":"private","closed_at":(status=="new_final").then_some("2026-01-01T00:00:00Z")}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/v1/workspaces/{WS}/{suffix}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        let result = operations::read(&state, person, read()).await.unwrap();
        assert_eq!(result["leader"], leader);
        assert_eq!(result["parent_open"], open);
        assert!(result.get("first_agent_started_at").is_none());
        assert!(!result.to_string().contains("private"));
    }
}

#[tokio::test]
async fn connecting_requires_worker_support_and_never_edits_a_listed_runtime() {
    use crate::services::{guild, security_readiness_service as readiness};
    use operations::Error;
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let config = guild::configured();
    let runtime = config.runtime_id.clone();
    state.guild = Some(std::sync::Arc::new(config));
    let connect = || request_change(json!({"kind":"connect_nyxid"}), Uuid::new_v4());
    assert!(serde_json::from_value::<operations::Change>(json!({
        "workspace":WS,"key":Uuid::new_v4(),"action":{"kind":"connect_nyxid","scopes":["workspace_read"]}
    })).is_err());
    let response = crate::handlers::assistant_workspaces::change(
        workspace_policy(),
        axum::extract::State(state.clone()),
        auth.clone(),
        Ok(axum::Json(connect())),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(response).await, json!({"error":"agents_disabled"}));
    assert!(server.received_requests().await.unwrap().is_empty());
    let user = auth.user_id.to_string();
    readiness::ready_test_replica(&state.db).await;
    for key in [
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
    ] {
        flags::set_platform_override(
            &state.db,
            key,
            &flags::FlagTarget::User(user.clone()),
            true,
            &user,
        )
        .await
        .unwrap();
    }
    let root = format!("/v1/workspaces/{WS}");
    let scopes = json!(["agents_manage", "work_perform", "work_create"]);
    let connection = json!({"runtime_id":runtime,"delivery_state":"healthy","scopes":scopes});
    for (exists, matches) in [(true, true), (true, false), (false, true)] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path(root.clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id":WS,"name":"Team","owner":{"type":"person","id":user},
                "state":"active","revision":1,"spend_unit":"credit"
            })))
            .mount(&server)
            .await;
        let items = if exists {
            let mut row = connection.clone();
            if !matches {
                row["scopes"] = json!(["agents_manage"]);
            }
            vec![row]
        } else {
            vec![]
        };
        Mock::given(method("GET"))
            .and(path(format!("{root}/runtimes")))
            .respond_with(move |request: &wiremock::Request| {
                let body = if request
                    .url
                    .query_pairs()
                    .any(|(k, v)| k == "cursor" && v == "after")
                {
                    json!({"items":items})
                } else {
                    json!({"items":[],"next_cursor":"after"})
                };
                ResponseTemplate::new(200).set_body_json(body)
            })
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("{root}/runtimes/{runtime}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(&connection))
            .mount(&server)
            .await;
        let result = operations::change(&state, person, connect()).await;
        let requests = server.received_requests().await.unwrap();
        if exists {
            if matches {
                assert_eq!(result, Ok(json!({"ok":true})));
            } else {
                assert_eq!(result, Err(Error::Conflict));
            }
            assert_eq!(requests.len(), 3);
        } else {
            assert_eq!(result, Ok(json!({"ok":true})));
            assert_eq!(requests.len(), 4);
            assert_eq!(
                requests[3].body_json::<Value>().unwrap(),
                json!({"scopes":scopes})
            );
            assert!(!requests[3].headers.contains_key("idempotency-key"));
        }
        assert!(
            requests
                .iter()
                .all(|r| is_profile(&r.headers["authorization"].to_str().unwrap()[7..]))
        );
    }
    readiness::stop_test_replica(&state.db).await;
}

#[tokio::test]
async fn resume_requires_the_exact_interrupted_assignment_and_uses_the_person() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let item = format!("/v1/workspaces/{WS}/work-items/{ITEM}");
    let run = "run_00000000000000000000000001";
    let different = "run_00000000000000000000000002";
    let key = Uuid::new_v4();
    Mock::given(method("GET"))
        .and(path(&item))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id":ITEM,"key":"P-1","title":"Test","goal":"Test","status":"waiting","originator":"mem_00000000000000000000000000",
            "waiting_for":{"type":"authorization","reason":"Check what happened"},
            "holds":[],"blocked_by":[],"acceptance_criteria":[],"fence":7,"resume_run":different}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{item}/resume")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":ITEM})))
        .expect(1)
        .mount(&server)
        .await;
    let query =
        || serde_json::from_value(json!({"view":"item","workspace":WS,"item":ITEM})).unwrap();
    let request = |id: &str| {
        serde_json::from_value(
            json!({"workspace":WS,"key":key,"action":{"kind":"resume","item":ITEM,"run":id}}),
        )
        .unwrap()
    };
    let first = operations::read(&state, person, query()).await.unwrap();
    assert!(first.get("resume_run").is_none() && first.get("fence").is_none());
    assert!(matches!(
        operations::change(&state, person, request(run)).await,
        Err(operations::Error::Changed)
    ));
    state
        .db
        .collection::<bson::Document>(crate::models::guild_run::COLLECTION_NAME)
        .insert_one(doc! {
        "workspace_id":WS,"item":ITEM,"fence":7_i64,"run_id":run,"restart_pause":true})
        .await
        .unwrap();
    let next = operations::read(&state, person, query()).await.unwrap();
    assert_eq!(next["resume_run"], run);
    assert!(matches!(
        operations::change(&state, person, request(different)).await,
        Err(operations::Error::Changed)
    ));
    operations::change(&state, person, request(run))
        .await
        .unwrap();
    let calls = server.received_requests().await.unwrap();
    let sent = calls.last().unwrap();
    assert_eq!(sent.headers["idempotency-key"], key.to_string());
    assert!(!sent.headers.contains_key("acting-as"));
    assert!(sent.headers.contains_key("authorization"));
    assert_eq!(
        sent.body_json::<Value>().unwrap(),
        json!({"run_id":run,"note":""})
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn departments_page_is_bounded_and_only_projects_team_facts() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&format!("{}/api/", server.uri())).await;
    let person = Person::authenticated(&auth).unwrap();
    let fields = json!({
        "id":DEP,"name":"Editorial","description":"<b>Copy</b>","revision":4,
        "instructions":"Check each line.\n逐行核对。",
        "leader":{"type":"agent","id":AGENT},"members":[{"type":"agent","id":AGENT}],
        "routing":"leader","state":"active"
    });
    let mut row = fields.clone();
    row["extensions"] = json!({"private":true});
    let cursor = "?//example.test/%2F&limit=200";
    let read = || {
        serde_json::from_value(json!({"workspace":WS,"view":"departments","cursor":cursor}))
            .unwrap()
    };
    for (count, status) in [(1, 200), (31, 200), (1, 403)] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/workspaces/{WS}/departments")))
            .and(wiremock::matchers::query_param("cursor", cursor))
            .and(wiremock::matchers::query_param("limit", "30"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"items":vec![row.clone(); count],"next_cursor":"next"})),
            )
            .mount(&server)
            .await;
        let result = operations::read(&state, person, read()).await;
        if status == 403 {
            assert_eq!(result, Err(operations::Error::Refused));
        } else if count > 30 {
            assert_eq!(result, Err(operations::Error::Unavailable));
        } else {
            assert_eq!(
                result.unwrap(),
                json!({"items":[fields],"next_cursor":"next"})
            );
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(is_profile(
            &requests[0].headers["authorization"].to_str().unwrap()[7..]
        ));
    }
}

#[tokio::test]
async fn historical_names_include_access_state_without_subjects_or_roles() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    Mock::given(path(format!("/v1/workspaces/{WS}/members")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[
          {"id":MEMBER,"display_name":"Taylor","active":false,"role":"admin","subject":"private"}
        ]})))
        .mount(&server)
        .await;
    let members = serde_json::from_value(json!({"workspace":WS,"view":"members"})).unwrap();
    assert_eq!(
        operations::read(&state, person, members).await.unwrap(),
        json!({"items":[{"id":MEMBER,"display_name":"Taylor","active":false}]})
    );
}

#[tokio::test]
async fn department_changes_keep_the_original_revision_and_the_person_on_retries() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let other = "agt_00000000000000000000000001";
    let fields = json!({"name":"Editorial","description":"Copy","leader":AGENT,
          "instructions":"🧪".repeat(20_000),"members":[other],"routing":"open"});
    let mut update = fields.clone();
    update["leader"] = json!({"type":"agent","id":AGENT});
    update["members"] = json!([{"type":"agent","id":other}]);
    let mut create = update.clone();
    create["limits"] = json!({});
    create["extensions"] = json!({});
    let path_base = format!("/v1/workspaces/{WS}/departments");
    let single = format!("{path_base}/{DEP}");
    for (action, endpoint, expected, status) in [
        (
            json!({"kind":"create_department","fields":fields}),
            path_base.as_str(),
            create,
            201,
        ),
        (
            json!({"kind":"edit_department","department":DEP,"revision":7,"fields":fields}),
            single.as_str(),
            update.clone(),
            200,
        ),
        (
            json!({"kind":"edit_department","department":DEP,"revision":7,"fields":{"instructions":""}}),
            single.as_str(),
            json!({"instructions":""}),
            200,
        ),
        (
            json!({"kind":"edit_department","department":DEP,"revision":7,"fields":{"description":""}}),
            single.as_str(),
            json!({"description":""}),
            200,
        ),
        (
            json!({"kind":"archive_department","department":DEP,"revision":7}),
            single.as_str(),
            json!({"state":"archived"}),
            200,
        ),
        (
            json!({"kind":"archive_department","department":DEP,"revision":7}),
            single.as_str(),
            json!({"state":"archived"}),
            412,
        ),
        (
            json!({"kind":"edit_department","department":DEP,"revision":7,"fields":fields}),
            single.as_str(),
            update.clone(),
            412,
        ),
    ] {
        server.reset().await;
        let key = Uuid::new_v4();
        Mock::given(method(if status == 201 { "POST" } else { "PATCH" }))
            .and(path(endpoint))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"id":DEP,"instructions":"private"})),
            )
            .mount(&server)
            .await;
        for _ in 0..2 {
            let response = crate::handlers::assistant_workspaces::change(
                workspace_policy(),
                axum::extract::State(state.clone()),
                auth.clone(),
                Ok(axum::Json(request_change(action.clone(), key))),
            )
            .await;
            if status == 412 {
                assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
                assert_eq!(body(response).await, json!({"error":"changed"}));
            } else {
                assert_eq!(body(response).await, json!({"ok":true}));
            }
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        for sent in requests {
            assert_eq!(sent.headers["idempotency-key"], key.to_string());
            assert!(is_profile(
                &sent.headers["authorization"].to_str().unwrap()[7..]
            ));
            assert_eq!(
                sent.headers.get("if-match").map(|x| x.to_str().unwrap()),
                (status != 201).then_some("\"7\"")
            );
            assert_eq!(sent.body_json::<Value>().unwrap(), expected);
        }
    }
    server.reset().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/workspaces/{WS}/work-items")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":ITEM})))
        .mount(&server)
        .await;
    let action = json!({"kind":"create","title":" Copy\r\n\n the page\u{2028}","goal":"Publish\nit","assignee":DEP});
    operations::change(&state, person, request_change(action, Uuid::new_v4()))
        .await
        .unwrap();
    let sent = server.received_requests().await.unwrap();
    let sent = sent[0].body_json::<Value>().unwrap();
    assert_eq!(sent["assignee"], json!({"type":"department","id":DEP}));
    assert_eq!(sent["title"], "Copy the page");
    assert_eq!(sent["goal"], "Publish\nit");
}

#[tokio::test]
async fn invalid_department_fields_ids_and_routing_targets_never_reach_the_receiver() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for action in [
        json!({"kind":"archive_department","department":format!("{DEP}/../x"),"revision":1}),
        json!({"kind":"archive_department","department":AGENT,"revision":1}),
        json!({"kind":"archive_department","department":DEP}),
        json!({"kind":"archive_department","department":DEP,"revision":1,"state":"active"}),
        json!({"kind":"route","ask":ASK,"assignee":MEMBER}),
        json!({"kind":"assign","item":ITEM,"assignee":MEMBER}),
        json!({"kind":"decide","ask":ASK,"choice":"reassign","assignee":MEMBER}),
        json!({"kind":"create","title":"Title","goal":"Goal","assignee":MEMBER}),
        json!({"kind":"create_department","fields":{"name":"Design","leader":MEMBER,"routing":"open"}}),
        json!({"kind":"create_department","fields":{"name":"Design","leader":AGENT,"members":[MEMBER],"routing":"leader"}}),
        json!({"kind":"edit_department","department":DEP,"revision":1,"fields":{"leader":MEMBER}}),
        json!({"kind":"edit_department","department":DEP,"revision":1,"fields":{"members":[MEMBER]}}),
        json!({"kind":"route","ask":ASK,"assignee":DEP}),
        json!({"kind":"assign","item":ITEM,"assignee":format!("{DEP}?x")}),
        json!({"kind":"edit_department","department":DEP,"revision":1,"fields":{"instructions":false}}),
        json!({"kind":"edit_department","department":DEP,"revision":1,"fields":{"leader":{"type":"member","id":AGENT}}}),
    ] {
        assert!(
            serde_json::from_value::<operations::Change>(
                json!({"workspace":WS,"key":Uuid::new_v4(),"action":action})
            )
            .is_err()
        );
    }
    for fields in [
        json!({}),
        json!({"name":"  "}),
        json!({"name":"文".repeat(101)}),
        json!({"description":"x".repeat(2001)}),
        json!({"instructions":"字".repeat(20_001)}),
        json!({"instructions":"hidden\u{202e}order"}),
        json!({"instructions":"api_key=private"}),
        json!({"routing":"future"}),
        json!({"members":vec![AGENT;201]}),
    ] {
        let action =
            json!({"kind":"edit_department","department":DEP,"revision":1,"fields":fields});
        assert_eq!(
            operations::change(&state, person, request_change(action, Uuid::new_v4())).await,
            Err(operations::Error::Invalid)
        );
    }
    for revision in [0_u64, 9_007_199_254_740_992] {
        let action = json!({"kind":"archive_department","department":DEP,"revision":revision});
        assert_eq!(
            operations::change(&state, person, request_change(action, Uuid::new_v4())).await,
            Err(operations::Error::Invalid)
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn team_page_only_links_live_owned_agents_on_the_configured_runtime() {
    use crate::models::{assistant_agent, guild_share};
    use bson::{Document, doc};
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&format!("{}/api", server.uri())).await;
    let config = crate::services::guild::configured();
    let runtime = config.runtime_id.clone();
    state.guild = Some(std::sync::Arc::new(config));
    let person = Person::authenticated(&auth).unwrap();
    let owner = person.user.to_string();
    let mut agents = vec![];
    for n in 0..6 {
        let remote = format!("agt_{n:026}");
        let local = Uuid::new_v4().to_string();
        state
            .db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .insert_one(doc! {"_id":&local,"user_id":if n==2{"other"}else{&owner},
            "kind":if n==0{"nyxbot"}else{"specialist"},
            "destroyed_at":if n==3{Some(bson::DateTime::now())}else{None}})
            .await
            .unwrap();
        state
            .db
            .collection::<Document>(guild_share::COLLECTION_NAME)
            .insert_one(
                doc! {"agent_id":&local,"remote_id":&remote,"user_id":&owner,"desired":true,
                "workspace_id":WS,"runtime_id":&runtime},
            )
            .await
            .unwrap();
        agents.push(json!({"id":remote,"revision":1,"name":"Writer",
          "runtime_id":if n==4{"rtm_00000000000000000000000000"}else{&runtime},
          "runtime_name":"private","external_id":if n==5{"mismatch"}else{&local},
          "capabilities":[],"state":"active","enabled":true,"connected":true,"department_ids":[DEP],
          "department_count":1,"active_runs":1,"max_concurrent_runs":2,
          "last_seen_at":"2023-01-01T12:00:00Z",
          "may_start":{"allowed":true,"obstacles":if n==0{vec!["offline"]}else{vec![]}},
          "works_on":[{"work_item_id":ITEM,"root_id":ITEM,"run_id":"run_00000000000000000000000000","key":"T-1","title":"Plan"}]}));
    }
    let team = json!({"departments":[{"id":DEP,"name":"Studio","leader":AGENT,"revision":1,"person":false,
        "member_count":6,"max_concurrent_runs":6,"roles":[{"name":"Editor"}]}],"agents":agents,"coordinator":AGENT,"partial":true,
        "next_cursor":"more","as_of":"0000000000000000001"});
    Mock::given(path(format!("/api/v1/workspaces/{WS}/team")))
        .and(wiremock::matchers::query_param("limit", "30"))
        .and(wiremock::matchers::query_param("may_start_for", "new"))
        .respond_with(ResponseTemplate::new(200).set_body_json(team))
        .mount(&server)
        .await;
    let read = || serde_json::from_value(json!({"view":"team","workspace":WS})).unwrap();
    flag(&state, &auth, false).await;
    assert_eq!(
        operations::read(&state, person, read()).await,
        Err(operations::Error::Refused)
    );
    flag(&state, &auth, true).await;
    let result = operations::read(&state, person, read()).await.unwrap();
    assert_eq!(result["coordinator"], AGENT);
    assert_eq!(result["partial"], true);
    assert_eq!(result["next_cursor"], "more");
    assert_eq!(result["agents"][0]["chat"]["kind"], "nyxbot");
    assert_eq!(result["departments"][0]["has_roles"], true);
    assert_eq!(result["agents"][0]["offline"], true);
    assert_eq!(result["agents"][1]["offline"], false);
    assert_eq!(
        result["agents"][0]["last_seen_at"],
        result["agents"][1]["last_seen_at"]
    );
    assert!(
        result["agents"][0]["last_seen_at"]
            .as_str()
            .unwrap()
            .starts_with("2023-")
    );
    assert_eq!(
        result["agents"][1]["chat"]["agent"],
        agents[1]["external_id"]
    );
    for (i, a) in agents.iter().enumerate().skip(2) {
        assert!(result["agents"][i]["chat"].is_null());
        assert!(
            !result
                .to_string()
                .contains(a["external_id"].as_str().unwrap())
        );
    }
    for secret in ["private", "run_id", "external_id", "runtime_id"] {
        assert!(!result.to_string().contains(secret));
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn work_tree_accepts_a_child_and_keeps_hidden_blockers_and_omissions_explicit() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let root = format!("wrk_{:026}", 1);
    let blocker = format!("wrk_{:026}", 2);
    let now = "2026-12-24T00:00:00Z";
    let mut tree = json!({"root_id":root,"left_out":1,"partial":false,"next_cursor":"next","as_of":"0000000000000000003",
      "items":[{"id":ITEM,"parent_id":root,"key":"T-2","revision":2,"title":"Plan","status":"waiting",
      "goal":"private","holds":[],"assignee":{"type":"agent","id":AGENT},"department_id":DEP,"blocked_by":[blocker],
      "asks":[{"id":ASK,"kind":"decision","to":{"type":"member","id":MEMBER},"pass_reason":"no_credit","detail":"private"}],
      "created_at":now,"updated_at":now,"handoffs":2}],
      "outside":[{"id":blocker}],"agents":[{"id":AGENT,"name":"Writer","runtime_id":"rtm_00000000000000000000000000","external_id":"private","state":"active"}]});
    for n in 1..=21 {
        let mut ask = json!({"id":format!("ask_{n:026}"),"kind":"question",
            "to":{"type":"member","id":format!("mem_{n:026}")},"detail":"private"});
        if n == 21 {
            ask["pass_reason"] = json!("no_credit");
        }
        tree["items"][0]["asks"].as_array_mut().unwrap().push(ask);
    }
    Mock::given(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}/tree")))
        .and(wiremock::matchers::query_param("cursor", "a+b"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tree))
        .mount(&server)
        .await;
    let read = serde_json::from_value(
        json!({"view":"work_tree","workspace":WS,"item":ITEM,"cursor":"a+b"}),
    )
    .unwrap();
    let result = operations::read(&state, person, read).await.unwrap();
    assert_eq!(result["root_id"], root);
    let asks = result["items"][0]["asks"].as_array().unwrap();
    assert_eq!(asks.len(), 20);
    assert_eq!(asks[0]["id"], format!("ask_{:026}", 21));
    assert_eq!(asks[0]["pass_reason"], "no_credit");
    assert_eq!(result["items"][0]["asks_left_out"], 2);
    assert_eq!(asks[0]["to"]["id"], format!("mem_{:026}", 21));
    assert_eq!(asks[19]["to"]["id"], format!("mem_{:026}", 2));
    assert_eq!(result["items"][0]["handoffs"], 2);
    assert!(result["outside"][0]["title"].is_null());
    assert_eq!(result["left_out"], 1);
    assert!(!result.to_string().contains("private"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn map_rejects_invalid_targets_oversize_and_looping_pages_and_projects_open_waits() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for fields in [
        json!({"view":"work_tree","workspace":WS}),
        json!({"view":"team","workspace":WS,"item":ITEM}),
        json!({"view":"waits","workspace":WS,"item":ITEM}),
    ] {
        assert_eq!(
            operations::read(&state, person, serde_json::from_value(fields).unwrap()).await,
            Err(operations::Error::Invalid)
        );
    }
    assert!(
        serde_json::from_value::<operations::Read>(
            json!({"view":"work_tree","workspace":WS,"item":"../work"})
        )
        .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    let ask = json!({"id":ASK,"work_item_id":ITEM,"state":"open","pass_reason":"no_credit","to":{"type":"member","id":MEMBER},"body":{"kind":"decision","detail":"private"}});
    for (n, rows) in [vec![ask.clone(); 31], vec![], vec![ask]]
        .into_iter()
        .enumerate()
    {
        Mock::given(path(format!("/v1/workspaces/{WS}/asks")))
            .and(wiremock::matchers::query_param("state", "open"))
            .and(wiremock::matchers::query_param("cursor", n.to_string()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"items":rows,"next_cursor":"1"})),
            )
            .mount(&server)
            .await;
        let read =
            serde_json::from_value(json!({"view":"waits","workspace":WS,"cursor":n.to_string()}))
                .unwrap();
        let result = operations::read(&state, person, read).await;
        if n == 2 {
            let result = result.unwrap();
            assert_eq!(result["items"][0]["item"], ITEM);
            assert_eq!(result["items"][0]["id"], ASK);
            assert_eq!(result["items"][0]["pass_reason"], "no_credit");
            assert!(!result.to_string().contains("private"));
        } else {
            assert_eq!(result, Err(operations::Error::Unavailable));
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn agent_ask_reads_show_when_and_where_the_request_moves() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let from = json!({"type":"member","id":MEMBER});
    let created = "2026-12-24T00:00:00Z";
    let deadline = "2026-12-24T01:00:00Z";
    let ask = json!({"id":ASK,"work_item_id":ITEM,"from":from,"to":{"type":"agent","id":AGENT},
        "state":"open","body":{"kind":"question","text":"Ready?","choices":[]},
        "created_at":created,"escalates_at":deadline});
    Mock::given(path(format!("/v1/workspaces/{WS}/asks")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[ask]})))
        .mount(&server)
        .await;
    Mock::given(path(format!("/v1/workspaces/{WS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":WS,"name":"Studio","revision":3,"state":"active",
            "owner":{"type":"person","id":auth.user_id},"escalation_contact":MEMBER
        })))
        .mount(&server)
        .await;
    for query in [
        json!({"view":"waits","workspace":WS}),
        json!({"view":"questions","workspace":WS,"item":ITEM}),
    ] {
        let read = serde_json::from_value(query).unwrap();
        let page = operations::read(&state, person, read).await.unwrap();
        let row = &page["items"][0];
        assert_eq!(row["from"], from);
        assert_eq!(row["created_at"], created);
        assert_eq!(row["escalates_at"], deadline);
    }
    let read = serde_json::from_value(json!({"view":"workspace","workspace":WS})).unwrap();
    let place = operations::read(&state, person, read).await.unwrap();
    assert_eq!(place["escalation_contact"], MEMBER);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn set_review_patches_only_the_policy_at_the_seen_revision() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let agent = json!({"type":"agent","id":AGENT});
    let member = json!({"type":"member","id":MEMBER});
    let change = |reviewer: &Value| json!({"kind":"set_review","item":ITEM,"revision":7,"reviewer":reviewer});
    for bad in [&member, &json!({"type":"me","id":MEMBER})] {
        assert!(
            serde_json::from_value::<operations::Change>(json!({
                "workspace":WS,"key":Uuid::new_v4(),"action":change(bad)
            }))
            .is_err()
        );
    }
    Mock::given(path("/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subject":auth.user_id,"person_present":true,
            "memberships":[{"workspace_id":WS,"member_id":MEMBER,"role":"member"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    for (choice, policy) in [
        (agent.clone(), json!({"type":"reviewer","reviewer":agent})),
        (
            json!({"type":"me"}),
            json!({"type":"reviewer","reviewer":member}),
        ),
        (json!({"type":"none"}), json!({"type":"none"})),
    ] {
        let key = Uuid::new_v4();
        let request = request_change(change(&choice), key);
        let result = operations::change(&state, person, request).await.unwrap();
        assert_eq!(result, json!({"ok":true}));
        let calls = server.received_requests().await.unwrap();
        let sent = calls.last().unwrap();
        assert_eq!(sent.headers["if-match"], r#""7""#);
        assert_eq!(sent.headers["idempotency-key"], key.to_string());
        assert_eq!(sent.body_json::<Value>().unwrap(), json!({"review":policy}));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn set_review_returns_public_refusals() {
    use operations::Error;
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let invalid = json!({"code":"invalid_request","errors":[{"field":"/review/reviewer/id","message":"private"}]});
    for (status, body, expected) in [
        (412, json!({"code":"changed"}), Error::Changed),
        (
            409,
            json!({"code":"invalid_state"}),
            Error::Reason(StatusCode::CONFLICT, "invalid_state"),
        ),
        (
            409,
            json!({"code":"not_independent"}),
            Error::Reason(StatusCode::CONFLICT, "not_independent"),
        ),
        (
            400,
            invalid.clone(),
            Error::Reason(StatusCode::BAD_REQUEST, "reviewer_unavailable"),
        ),
        (
            422,
            invalid,
            Error::Reason(StatusCode::UNPROCESSABLE_ENTITY, "reviewer_unavailable"),
        ),
        (403, json!({"code":"refused"}), Error::Refused),
    ] {
        server.reset().await;
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let action = json!({"kind":"set_review","item":ITEM,"revision":7,
            "reviewer":{"type":"agent","id":AGENT}});
        let result =
            operations::change(&state, person, request_change(action, Uuid::new_v4())).await;
        assert_eq!(result, Err(expected));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn activity_filters_newest_and_only_links_visible_items() {
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let event = |seq: u64, kind: &str, id: &str| {
        json!({
            "id":format!("evt_{seq:026}"),"type":kind,"specversion":"1.0","source":"private","subject":id,
            "time":"2026-12-24T01:00:00Z","datacontenttype":"application/json","dataschema":"private",
            "workspaceid":WS,"sequence":format!("{seq:019}"),"actortype":"agent","actorid":AGENT,
            "data":{"work_item":{"id":id,"key":"T-1","status":"working","root_id":ITEM,
            "revision":1,"originator":MEMBER,"priority":"normal","creator_ref":"private"},
            "from":"queued","cause":"claim","failure_code":"private"}
        })
    };
    let page = json!({"items":[event(8,"work_item.moved",ITEM),event(7,"future.type",ITEM),
        event(6,"work_item.moved","wrk_00000000000000000000000001")],
        "through":"0000000000000000005","more":true,
        "work_items":[{"id":ITEM,"title":"Write","key":"T-1","root_id":ITEM}]});
    Mock::given(path(format!("/v1/workspaces/{WS}/events")))
        .and(query_param("order", "newest"))
        .and(query_param("before", "0000000000000000009"))
        .and(query_param("agent_id", AGENT))
        .and(query_param("root_id", ITEM))
        .and(query_param("type", "work_item.moved"))
        .and(query_param("limit", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&page))
        .mount(&server)
        .await;
    let read = |kind: &str| {
        serde_urlencoded::from_str(&format!(
        "view=activity&workspace={WS}&agent={AGENT}&root={ITEM}&kind={kind}&cursor=0000000000000000009")).unwrap()
    };
    let result = operations::read(&state, person, read("started"))
        .await
        .unwrap();
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["actor"]["id"], AGENT);
    assert_eq!(result["items"][0]["item"]["title"], "Write");
    assert_eq!(result["items"][0]["kind"], "started");
    assert!(!result.to_string().contains("private"));
    let empty = operations::read(&state, person, read("failed"))
        .await
        .unwrap();
    assert_eq!(
        empty,
        json!({"items":[],"next_cursor":"0000000000000000005"})
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_costs_only_identify_agent_rows_and_never_join_totals() {
    use operations::cma::tests::RUNTIME;
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&server.uri()).await;
    let config = crate::services::guild::configured();
    let local = config.runtime_id.clone();
    state.guild = Some(std::sync::Arc::new(config));
    state.workspaces.as_mut().unwrap().cma_runtime =
        Some(RuntimeId::try_from(RUNTIME.to_owned()).unwrap());
    let person = Person::authenticated(&auth).unwrap();
    let second = "agt_00000000000000000000000001";
    let cma = "agt_00000000000000000000000002";
    let remote = "rtm_00000000000000000000000000";
    let base = format!("/v1/workspaces/{WS}");
    let row = |id: &str, n: u64, spend: u64| {
        json!({"id":id,"name":"Same name","runs":n+u64::from(spend>0),
        "runs_of_unknown_cost":n,"spend_micros":spend,"input_tokens":1100000,"output_tokens":100000})
    };
    let query = |by: &str| {
        serde_json::from_value(json!({"view":"usage","workspace":WS,"by":by,
            "from":"2026-12-01","to":"2026-12-20"}))
        .unwrap()
    };
    for (by, id) in [("root", ITEM), ("department", DEP), ("workspace", WS)] {
        Mock::given(path(format!("{base}/usage")))
            .and(query_param("by", by))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items":[row(id,3,257000)],"counted_since":"2026-11-01T00:00:00Z"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let page = operations::read(&state, person, query(by)).await.unwrap();
        let total = &page["items"][0];
        assert_eq!(total["spend_micros"], "257000");
        assert_eq!(total["runs_of_unknown_cost"], "3");
        assert!(total.get("credit_source").is_none() && total.get("tokens").is_none());
    }
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .any(|r| r.url.path() == base || r.url.path().ends_with("/agents"))
    );

    Mock::given(path(format!("{base}/usage")))
        .and(query_param("by", "agent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items":[row(AGENT,2,0),row(second,1,257000),row(cma,1,0)],"counted_since":"2026-11-01T00:00:00Z"
        })))
        .expect(3)
        .mount(&server)
        .await;
    for unit in ["credit", "USD"] {
        let _place = Mock::given(path(base.clone())).respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":WS,"name":"Example","owner":{"type":"person","id":"user"},"state":"active","revision":1,"spend_unit":unit
        }))).mount_as_scoped(&server).await;
        if unit == "credit" {
            let page = operations::read(&state, person, query("agent"))
                .await
                .unwrap();
            assert_eq!(page["items"][0]["runs_of_unknown_cost"], "2");
            assert!(page["items"][0].get("credit_source").is_none());
        }
        let _agents = Mock::given(path(format!("{base}/agents")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[
                {"id":AGENT,"runtime_id":remote,"name":"NyxID"},
                {"id":second,"runtime_id":local,"name":"Own AI plan"},
                {"id":cma,"runtime_id":RUNTIME,"name":"Same name"}
            ]})))
            .expect(u64::from(unit == "credit"))
            .mount_as_scoped(&server)
            .await;
        let page = operations::read(&state, person, query("agent"))
            .await
            .unwrap();
        let rows = &page["items"];
        assert_eq!(rows[1]["spend_micros"], "257000");
        if unit == "credit" {
            assert_eq!(rows[0]["credit_source"], "own_plan");
            assert_eq!(rows[0]["tokens"], "1200000");
            assert_eq!(rows[1]["credit_source"], "pending");
            assert!(rows[1].get("tokens").is_none());
            assert!(rows[1].get("amount_unreported").is_none());
            let expected: Value = serde_json::from_str(include_str!(
                "../../../../frontend/src/schemas/fixtures/workspace-cma-cost.json"
            ))
            .unwrap();
            assert_eq!(rows[2], expected);
            assert_eq!(
                operations::cost::monthly(&rows[2], "credit"),
                json!({"status":"unknown","spend_micros":"0","runs_of_unknown_cost":"1",
                    "credit_source":"pending","amount_unreported":true})
            );
        } else {
            assert!(rows[0].get("credit_source").is_none() && rows[0].get("tokens").is_none());
            assert!(rows[2].get("amount_unreported").is_none());
        }
        assert!(!page.to_string().contains("rtm_"));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn activity_keeps_hidden_spend_absent_and_uses_current_room_only() {
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let now = "2026-12-24T01:00:00Z";
    let unknown = json!({"id":AGENT,"name":"Writer","runs":1,"runs_of_unknown_cost":1,
        "input_tokens":1,"output_tokens":2,"detail":"private"});
    let mut known = unknown.clone();
    known["id"] = json!("agt_00000000000000000000000001");
    known["spend_micros"] = json!(u64::MAX);
    Mock::given(path(format!("/v1/workspaces/{WS}/usage")))
        .and(query_param("from", "2026-10-01"))
        .and(query_param("to", "2026-12-31"))
        .and(query_param("by", "agent"))
        .and(query_param("cursor", "a+b"))
        .and(query_param("limit", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items":[unknown,known],"counted_since":now,"next_cursor":"older"})))
        .mount(&server)
        .await;
    let read = || {
        serde_urlencoded::from_str(&format!(
            "view=usage&workspace={WS}&by=agent&from=2026-10-01&to=2026-12-31&cursor=a%2Bb"
        ))
        .unwrap()
    };
    flag(&state, &auth, false).await;
    assert_eq!(
        operations::read(&state, person, read()).await,
        Err(operations::Error::Refused)
    );
    flag(&state, &auth, true).await;
    let usage = operations::read(&state, person, read()).await.unwrap();
    assert!(usage["items"][0]["spend_micros"].is_null());
    assert_eq!(usage["items"][1]["spend_micros"], u64::MAX.to_string());
    assert_eq!(usage["items"][1]["runs_of_unknown_cost"], "1");
    assert_eq!(usage["next_cursor"], "older");
    assert!(!usage.to_string().contains("private"));
    Mock::given(path(format!("/v1/workspaces/{WS}/period-use"))).and(query_param("department_id",DEP))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"limits":[
            {"reason":"spend_per_day","period_seconds":86400,"limit":8,"used_up":false},
            {"reason":"spend_per_period","department_id":DEP,"period_seconds":60,"limit":3,"used":5,"used_up":true,"resets_at":now},
            {"reason":"runs_per_period","period_seconds":60,"limit":12,"used":5,"used_up":false,"next_room_at":now}
        ],"used_up":true,"resets_at":now}))).mount(&server).await;
    let period = operations::read(
        &state,
        person,
        serde_json::from_value(json!({
        "view":"period_use","workspace":WS,"department":DEP}))
        .unwrap(),
    )
    .await
    .unwrap();
    assert!(period["limits"][0]["used"].is_null());
    assert!(period["limits"][0]["left"].is_null());
    assert_eq!(period["limits"][1]["left"], "0");
    assert_eq!(period["limits"][2]["left"], "7");
    assert_eq!(period["resets_at"], now);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert!(is_profile(
            &request.headers["authorization"].to_str().unwrap()[7..]
        ));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn work_stats_pages_keep_ids_counts_and_fractional_times_under_the_persons_session() {
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let endpoint = format!("/v1/workspaces/{WS}/work-stats");
    let row = json!({"id":DEP,"name":"Research","completed":3,"timed":2,"failed":1,
        "canceled":0,"rejected":1,"mean_ms":12.5,"median_ms":12.5});
    let mut second = row.clone();
    second["id"] = json!("dep_00000000000000000000000001");
    second["private"] = json!("hidden");
    Mock::given(method("GET"))
        .and(path(endpoint.as_str()))
        .and(query_param("by", "department"))
        .and(query_param("from", "2026-04-01"))
        .and(query_param("to", "2026-04-30"))
        .and(query_param("limit", "200"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"items":[row,second],"next_cursor":"a+b"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let last = json!({"id":"unattributed","name":"","completed":1,"timed":0,"failed":0,
        "canceled":0,"rejected":0,"mean_ms":null,"median_ms":null});
    Mock::given(method("GET"))
        .and(path(endpoint.as_str()))
        .and(query_param("cursor", "a+b"))
        .and(query_param("by", "department"))
        .and(query_param("from", "2026-04-01"))
        .and(query_param("to", "2026-04-30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[last]})))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let read = async |suffix: &str| {
        let query = serde_urlencoded::from_str(&format!("view=work_stats&workspace={WS}&by=department&from=2026-04-01&to=2026-04-30&limit=200{suffix}")).unwrap();
        operations::read(&state, person, query).await.unwrap()
    };
    let first = read("").await;
    assert_eq!(first["status"], "ok");
    assert_eq!(first["items"][0], row);
    assert_eq!(first["items"][1]["id"], second["id"]);
    assert_eq!(first["items"][1]["name"], row["name"]);
    assert!(first["items"][1].get("private").is_none());
    assert_eq!(first["next_cursor"], "a+b");
    assert_eq!(
        read("&cursor=a%2Bb&all=false").await,
        json!({"status":"ok","items":[last],"next_cursor":null})
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert!(!request.url.query_pairs().any(|(key, _)| key == "all"));
        assert!(is_profile(
            &request.headers["authorization"].to_str().unwrap()[7..]
        ));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn work_stats_distinguish_unavailable_and_too_large_from_failed_or_empty_reports() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    use operations::Error;
    for (status, body, expected) in [
        (404, json!(null), Ok(json!({"status":"unavailable"}))),
        (
            503,
            json!({"code":"unavailable"}),
            Ok(json!({"status":"unavailable"})),
        ),
        (
            422,
            json!({"code":"range_too_large","items":[1]}),
            Ok(json!({"status":"range_too_large"})),
        ),
        (422, json!({"code":"invalid"}), Err(Error::Invalid)),
        (403, json!({}), Err(Error::Refused)),
        (500, json!({}), Err(Error::Unavailable)),
        (
            200,
            json!({"items":[{"id":AGENT,"name":"Research","completed":1,"timed":1,"failed":0,"canceled":0,"rejected":0,"mean_ms":null,"median_ms":null}]}),
            Err(Error::Unavailable),
        ),
        (
            200,
            json!({"items":[]}),
            Ok(json!({"status":"ok","items":[],"next_cursor":null})),
        ),
        (
            200,
            json!({"items":[],"next_cursor":"same"}),
            Err(Error::Unavailable),
        ),
    ] {
        server.reset().await;
        Mock::given(path(format!("/v1/workspaces/{WS}/work-stats")))
            .and(wiremock::matchers::query_param("by", "agent"))
            .and(wiremock::matchers::query_param("all", "true"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let query = serde_json::from_value(
            json!({"view":"work_stats","workspace":WS,"by":"agent","all":true,"cursor":"same"}),
        )
        .unwrap();
        let log = crate::slow_log::capture_warnings(async {
            assert_eq!(operations::read(&state, person, query).await, expected);
        })
        .await;
        // A report that is switched off or not there yet is no fault.
        assert_eq!(
            log.contains("Workspaces answered with a server error"),
            status == 500,
            "{status}: {log}"
        );
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn activity_rejects_unbounded_or_cross_view_queries_before_sending() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for q in [
        "view=activity&agent=../not-an-agent",
        "view=activity&kind=work_item.moved",
        "view=activity&cursor=1",
        "view=usage&from=2026-10-01&to=2027-01-01&by=root",
        "view=usage&from=2026-12-02&to=2026-12-01&by=agent",
        "view=usage&by=workspace",
        "view=work_stats&by=root",
        "view=work_stats&by=agent&from=2026-12-01",
        "view=work_stats&by=agent&from=2026-12-01&to=2026-11-30",
        "view=work_stats&by=department&from=2026-12-01&to=2026-12-30&all=true",
        "view=work_stats&by=agent&limit=201",
        "view=work_stats&by=agent&limit=0",
        "view=usage&by=agent&from=2026-12-01&to=2026-12-30&all=true",
        "view=period_use&cursor=abc",
        "view=workspace&kind=started",
    ] {
        if let Ok(read) = serde_urlencoded::from_str(&format!("workspace={WS}&{q}")) {
            assert_eq!(
                operations::read(&state, person, read).await,
                Err(operations::Error::Invalid)
            );
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    state.db.drop().await.unwrap();
}

async fn check_return(app: &Router, token: &str, pair: Value) -> Response {
    app.clone()
        .oneshot(
            Request::post("/api/v1/assistant/nyxagent/workspaces/share-return")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(pair.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn share_return_requires_exact_active_registration_even_for_public_clients() {
    let (mut state, auth) = fixture("https://unused.invalid").await;
    flag(&state, &auth, false).await;
    state.workspaces = None;
    let tokens = token_service::create_session_and_issue_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &auth.user_id.to_string(),
        None,
        None,
    )
    .await
    .unwrap();
    let token = &tokens.access_token;
    let clients = state
        .db
        .collection::<bson::Document>(crate::models::oauth_client::COLLECTION_NAME);
    let exact = "https://product.example/back?next=%2Fjobs&tab=a+b";
    let local = "http://127.0.0.1:9000/back";
    let native = "com.example.client:/back";
    client(&state, "app").await.unwrap();
    client(&state, "other").await.unwrap();
    // Include legacy unsafe registrations to exercise the execution-time policy.
    clients
        .update_one(
            doc! {"_id":"app"},
            doc! {"$set":{
                "client_type":"public","client_name":"<b>Studio</b>",
                "redirect_uris":[exact,local,native,"javascript:alert(1)","//product.example/back"]
            }},
        )
        .await
        .unwrap();
    let app = crate::routes::build_router_with_state(state.clone())
        .1
        .with_state(state.clone());
    let pair = |id: &str, address: &str| json!({"client_id":id,"return_to":address});
    for address in [exact, local, native] {
        let response = check_return(&app, token, pair("app", address)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["referrer-policy"], "no-referrer");
        assert_eq!(
            body(response).await,
            json!({"client_name":"<b>Studio</b>", "return_to":address})
        );
    }
    for invalid in [
        pair("missing", exact),
        pair("other", exact),
        pair("app", "https://example.com/cb"),
        pair("app", "http://127.0.0.1:9001/back"),
        pair("app", "http://127.0.0.1:9000/another"),
        pair("app", "http://127.0.0.1:9000/back?added=1"),
        pair("app", "com.example.client:/another"),
        pair("app", "https://product.example/back?next=%2fjobs&tab=a+b"),
        pair("app", "javascript:alert(1)"),
        pair("app", "//product.example/back"),
        json!({"client_id":"app"}),
        json!({"return_to":exact}),
        Value::Null,
    ] {
        let response = check_return(&app, token, invalid).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await, Value::Null);
    }
    clients
        .update_one(doc! {"_id":"app"}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let response = check_return(&app, token, pair("app", exact)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, Value::Null);
}

#[tokio::test]
async fn share_return_rejects_oauth_and_limits_the_person_across_clients() {
    // Keep all requests in the same fixed minute, even across a clock boundary.
    crate::services::coordination_service::TEST_RATE_WINDOW_NOW
        .scope(
            std::cell::Cell::new(bson::DateTime::now()),
            check_share_return_limit(),
        )
        .await;
}

async fn check_share_return_limit() {
    let (state, auth) = fixture("https://unused.invalid").await;
    let app = crate::routes::build_router_with_state(state.clone())
        .1
        .with_state(state.clone());
    client(&state, "app").await.unwrap();
    let oauth = jwt::generate_oauth_access_token(
        &state.jwt_keys,
        &state.config,
        &auth.user_id,
        "openid",
        None,
        None,
        None,
        None,
        None,
        "app",
    )
    .unwrap();
    let pair = json!({"client_id":"app","return_to":"https://example.com/cb"});
    let response = check_return(&app, &oauth, pair.clone()).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        body(response).await["details"]["credential_type"],
        "oauth_client"
    );

    let tokens = token_service::create_session_and_issue_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &auth.user_id.to_string(),
        None,
        None,
    )
    .await
    .unwrap();
    for _ in 0..30 {
        assert_eq!(
            check_return(&app, &tokens.access_token, Value::Null)
                .await
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        check_return(&app, &tokens.access_token, pair)
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let other = login(&state, false).await;
    let person = Person::authenticated(&other).unwrap();
    assert!(share_return(&state, person, None).await.is_ok());
    let ended = Person {
        sid: Uuid::new_v4(),
        ..person
    };
    assert!(matches!(
        share_return(&state, ended, None).await,
        Err(operations::Error::Refused)
    ));
}

#[tokio::test]
async fn work_picker_reads_may_start_for_the_person_and_the_exact_item() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&format!("{}/api", server.uri())).await;
    let person = Person::authenticated(&auth).unwrap();
    for (work, allowed, reason) in [("new", true, "disconnected"), (ITEM, false, "originator")] {
        let decision = json!({"allowed":allowed,"obstacles":[reason]});
        let row = json!({"id":AGENT,"name":"Reviewer","owner":{"type":"member","id":MEMBER},
            "runtime_id":"rtm_00000000000000000000000000","access":"department","state":"active","enabled":true,
            "may_start":decision,"last_seen_at":"2023-01-01T12:00:00Z"});
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/workspaces/{WS}/agents")))
            .and(wiremock::matchers::query_param("may_start_for", work))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[row]})))
            .expect(1)
            .mount(&server)
            .await;
        let query =
            serde_json::from_value(json!({"workspace":WS,"view":"agents","may_start_for":work}))
                .unwrap();
        let result = operations::read(&state, person, query).await.unwrap();
        assert_eq!(result["items"][0]["may_start"], decision);
        assert!(
            result["items"][0]["last_seen_at"]
                .as_str()
                .unwrap()
                .starts_with("2023-")
        );
    }
    let query = serde_json::from_value(json!({"workspace":WS,"view":"work","may_start_for":"new"}))
        .unwrap();
    assert!(matches!(
        operations::read(&state, person, query).await,
        Err(operations::Error::Invalid)
    ));
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_first_page_of_work_starts_with_the_newest_and_parts_keep_their_order() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&format!("{}/api", server.uri())).await;
    let person = Person::authenticated(&auth).unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/workspaces/{WS}/work-items")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[]})))
        .mount(&server)
        .await;
    for query in [
        json!({"workspace":WS,"view":"work"}),
        json!({"workspace":WS,"view":"work","cursor":"next"}),
        json!({"workspace":WS,"view":"parts","item":ITEM}),
    ] {
        let query = serde_json::from_value(query).unwrap();
        operations::read(&state, person, query).await.unwrap();
    }
    let order: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().ends_with("/work-items"))
        .map(|r| {
            let mut pairs = r.url.query_pairs();
            pairs
                .find(|(k, _)| k == "order")
                .map(|(_, v)| v.to_string())
        })
        .collect();
    assert_eq!(order, [Some("newest".into()), Some("newest".into()), None]);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_board_reads_one_status_and_the_times_of_each_work_item() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&format!("{}/api", server.uri())).await;
    let person = Person::authenticated(&auth).unwrap();
    let (updated, closed) = ("2026-12-28T10:00:00Z", "2026-12-28T11:00:00Z");
    let row = json!({"id":ITEM,"workspace_id":WS,"key":"EX-4","title":"Work","goal":"Goal","status":"completed",
        "originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[],"updated_at":updated,"first_agent_started_at":updated,"closed_at":closed});
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/workspaces/{WS}/work-items")))
        .and(wiremock::matchers::query_param("status", "completed"))
        .and(wiremock::matchers::query_param("order", "newest"))
        .and(wiremock::matchers::query_param("cursor", "next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[row]})))
        .expect(1)
        .mount(&server)
        .await;
    let read = async |query: Value| {
        operations::read(&state, person, serde_json::from_value(query).unwrap()).await
    };
    let page = read(json!({"workspace":WS,"view":"work","status":"completed","cursor":"next"}))
        .await
        .unwrap();
    assert_eq!(page["items"][0]["updated_at"], updated);
    assert_eq!(page["items"][0]["closed_at"], closed);
    assert_eq!(page["items"][0]["first_agent_started_at"], updated);
    for query in [
        json!({"workspace":WS,"view":"work","status":"unheard_of"}),
        json!({"workspace":WS,"view":"work","status":"queued","q":"EX-4"}),
        json!({"workspace":WS,"view":"work","status":"queued","item":ITEM}),
        json!({"workspace":WS,"view":"parts","status":"queued","item":ITEM}),
        json!({"workspace":WS,"view":"agents","status":"queued"}),
        json!({"workspace":WS,"view":"computer","status":"queued"}),
    ] {
        assert!(matches!(read(query).await, Err(operations::Error::Invalid)));
    }
}

#[tokio::test]
async fn agent_list_projects_only_one_visible_computer_label_per_agent() {
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&format!("{}/api", server.uri())).await;
    state.guild = Some(std::sync::Arc::new(crate::services::guild::configured()));
    let person = Person::authenticated(&auth).unwrap();
    let local = &state.guild.as_ref().unwrap().runtime_id;
    let mut rows = Vec::new();
    for label in [
        json!("Mac <East>"),
        json!("🖥".repeat(60)),
        json!("\u{3164}"),
        json!("\u{2800}"),
        json!("a".repeat(61)),
        json!("agt_00000000000000000000000007"),
        json!("125.0.0.1:80"),
        json!("12345678-1234-1234-1234-123456789abc"),
        json!("   "),
        json!("Desk\nMac"),
        json!("Desk\tMac"),
        json!("Desk\u{202e}Mac"),
        json!("\u{200b}"),
        json!("Desk\u{2028}Mac"),
        json!("Desk\u{2069}"),
        json!("\u{0301}"),
        json!(["Studio"]),
        json!("https://host.invalid"),
        json!("127.0.0.1"),
        json!("rtm_00000000000000000000000000"),
        json!("api_key=private"),
        Value::Null,
    ] {
        rows.push(json!({"name":"Agent","owner":{"type":"member","id":MEMBER},
            "runtime_id":"rtm_00000000000000000000000008","access":"owner","state":"active","enabled":true,
            "computer":"private","runtime_name":"private","extensions":{"nyxid.ai/computer":label,"another":"private"}}));
    }
    rows[0]["extensions"]["nyxid.ai/runs_with"] = json!({"model":"Astra","permission":"read_only"});
    let mut nyxid = rows[0].clone();
    nyxid["runtime_id"] = json!(local);
    let mut cma = rows[0].clone();
    cma["external_id"] = json!("gsh_11111111111111111111111111111111");
    let mut unknown = rows[0].clone();
    unknown["external_id"] = json!("gsh_other");
    unknown["extensions"] = json!({"computer":"private"});
    let mut identifier = rows[0].clone();
    identifier["external_id"] = json!("private");
    identifier["extensions"] = json!({"nyxid.ai/computer":"private"});
    let end = rows.len();
    rows.extend([nyxid, cma, unknown, identifier]);
    for (i, row) in rows.iter_mut().enumerate() {
        row["id"] = json!(format!("agt_{i:026}"));
    }
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/workspaces/{WS}/agents")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":rows})))
        .expect(1)
        .mount(&server)
        .await;
    let query = serde_json::from_value(json!({"workspace":WS,"view":"agents"})).unwrap();
    let result = operations::read(&state, person, query).await.unwrap();
    let items = result["items"].as_array().unwrap();
    assert_eq!(items[0]["computer"], "Mac <East>");
    assert_eq!(
        items[0]["runs_with"],
        json!({"model":"Astra","permission":"read_only"})
    );
    assert!(items[1..].iter().all(|row| row.get("runs_with").is_none()));
    assert_eq!(items[1]["computer"], "🖥".repeat(60));
    assert!(items[2..].iter().all(|a| a.get("computer").is_none()));
    assert_eq!(items[end + 1]["cma"], true);
    assert_eq!(items.iter().filter(|a| a.get("cma").is_some()).count(), 1);
    for key in [
        "private",
        "runtime_name",
        "extensions",
        "external_id",
        "gsh_",
    ] {
        assert!(!result.to_string().contains(key));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn agent_list_projects_public_description_without_private_metadata() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&format!("{}/api", server.uri())).await;
    let person = Person::authenticated(&auth).unwrap();
    let mut public = json!({"id":AGENT,"name":"NyxBot","description":"Reviews <scripts>","owner":{"type":"member","id":MEMBER},
        "runtime_id":"rtm_00000000000000000000000000","access":"owner","state":"active","enabled":true});
    public["model"] = json!("Default model");
    public["skills"] = json!([{"name":"Notes"}]);
    let mut row = public.clone();
    row["skills"][0]["uri"] = json!("private");
    row["skills"][0]["version"] = json!("private");
    row["external_id"] = json!("private");
    row["instructions"] = json!("private");
    row["extensions"] = json!({"private":true});
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/workspaces/{WS}/agents")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[row]})))
        .mount(&server)
        .await;
    let query = serde_json::from_value(json!({"workspace":WS,"view":"agents"})).unwrap();
    let result = operations::read(&state, person, query).await.unwrap();
    assert_eq!(result["items"][0], public);
    let ended = "2026-12-24T00:05:00Z";
    let run = json!({"id":"run_00000000000000000000000001","state":"submitted","ended_at":ended,
        "holder":{"type":"agent","id":AGENT},"model":"Chosen at admission",
        "started_at":"2026-12-24T00:00:00Z","spend_reporter":"private","usage":{"model":"private"}});
    let active = json!({"id":"run_00000000000000000000000002","state":"active",
        "holder":{"type":"agent","id":AGENT},"started_at":ended});
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/workspaces/{WS}/work-items/{ITEM}/runs"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[run,active]})))
        .mount(&server)
        .await;
    let query = serde_json::from_value(json!({"workspace":WS,"view":"runs","item":ITEM})).unwrap();
    let result = operations::read(&state, person, query).await.unwrap();
    assert_eq!(result["items"][0]["model"], "Chosen at admission");
    assert_eq!(result["items"][0]["ended_at"], ended);
    assert!(result["items"][1].get("ended_at").is_none());
    assert!(!result.to_string().contains("private"));
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_stop_exposes_only_time_and_reason_and_classifies_a_racing_write() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let base = format!("/v1/workspaces/{WS}");
    let at = "2026-12-22T10:00:00Z";
    Mock::given(path(&base)).respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "id":WS,"name":"Team","owner":{"type":"person","id":"owner"},"state":"active","revision":2,
        "stopped":{"at":at,"reason":"<check>","actor":"private"}
    }))).mount(&server).await;
    let read = serde_json::from_value(json!({"workspace":WS,"view":"workspace"})).unwrap();
    let result = operations::read(&state, person, read).await.unwrap();
    assert_eq!(result["stopped"], json!({"at":at,"reason":"<check>"}));
    Mock::given(path(format!("{base}/work-items")))
        .respond_with(
            ResponseTemplate::new(409).set_body_json(
                json!({"code":"invalid_state","current":"stopped","detail":"private"}),
            ),
        )
        .mount(&server)
        .await;
    let request = serde_json::from_value(json!({"workspace":WS,"key":Uuid::new_v4(),
        "action":{"kind":"create","title":"One","goal":"Two"}}))
    .unwrap();
    assert_eq!(
        operations::change(&state, person, request).await,
        Err(operations::Error::Reason(
            StatusCode::CONFLICT,
            "workspace_stopped"
        ))
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn oversized_success_shrinks_only_the_page_and_keeps_the_cursor() {
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for limit in ["30", "15"] {
        let response = if limit == "30" {
            ResponseTemplate::new(200).set_body_bytes(vec![b' '; (2 << 20) + 1])
        } else {
            ResponseTemplate::new(200).set_body_json(json!({"items":[],"next_cursor":"next"}))
        };
        Mock::given(method("GET"))
            .and(path(format!("/v1/workspaces/{WS}/work-items")))
            .and(query_param("order", "newest"))
            .and(query_param("cursor", "a+b/="))
            .and(query_param("limit", limit))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
    }
    let read =
        serde_json::from_value(json!({"view":"work","workspace":WS,"cursor":"a+b/="})).unwrap();
    let page = operations::read(&state, person, read).await.unwrap();
    assert_eq!(page["next_cursor"], "next");
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn board_search_forwards_the_key_and_cursor_only_for_work() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/work-items")))
        .and(wiremock::matchers::query_param("q", "FIX-32"))
        .and(wiremock::matchers::query_param("cursor", "more"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[]})))
        .expect(1)
        .mount(&server)
        .await;
    let query =
        serde_json::from_value(json!({"view":"work","workspace":WS,"q":"fix-32","cursor":"more"}))
            .unwrap();
    operations::read(&state, person, query).await.unwrap();
    for args in [
        json!({"view":"item","workspace":WS,"item":ITEM,"q":"FIX-32"}),
        json!({"view":"work","workspace":WS,"q":"a".repeat(201)}),
    ] {
        assert!(matches!(
            operations::read(&state, person, serde_json::from_value(args).unwrap()).await,
            Err(operations::Error::Invalid)
        ));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn board_costs_exclude_siblings_and_do_not_total_a_hidden_part() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let root = "wrk_00000000000000000000000001";
    let start = "2026-12-24T10:00:00Z";
    let item = json!({"id":ITEM,"workspace_id":WS,"first_agent_started_at":start,"root_id":root,"parent_id":root,"key":"EX-4","title":"Work","goal":"Goal","status":"completed",
        "originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[],"usage":{"spend_micros":1,"runs_of_unknown_cost":0}});
    Mock::given(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(item.clone()))
        .mount(&server)
        .await;
    let path_items = format!("/v1/workspaces/{WS}/work-items");
    let row = |n, parent: Option<&str>, usage: Value| json!({"workspace_id":WS,"id":format!("wrk_{n:026}"),"root_id":root,"parent_id":parent,"usage":usage});
    let spend = json!({"spend_micros":14,"runs_of_unknown_cost":0});
    let child = row(2, Some(ITEM), spend.clone());
    let first = json!({"items":[row(1,None,spend.clone()),item,row(3,Some(root),spend.clone()),child],"next_cursor":"next"});
    for hidden in [true, false] {
        let last = if hidden {
            json!({"runs_of_unknown_cost":0})
        } else {
            spend.clone()
        };
        let next = json!({"items":[row(4,child["id"].as_str(),last)]});
        let data = first.clone();
        let guard = Mock::given(path(path_items.clone()))
            .and(wiremock::matchers::query_param("root_id", root))
            .respond_with(move |request: &wiremock::Request| {
                ResponseTemplate::new(200).set_body_json(
                    if request
                        .url
                        .query_pairs()
                        .any(|(k, v)| k == "cursor" && v == "next")
                    {
                        &next
                    } else {
                        &data
                    },
                )
            })
            .expect(2)
            .mount_as_scoped(&server)
            .await;
        let query =
            serde_json::from_value(json!({"view":"item","workspace":WS,"item":ITEM})).unwrap();
        let detail = operations::read(&state, person, query).await.unwrap();
        assert_eq!(detail["first_agent_started_at"], start);
        let cost = &detail["cost"];
        assert_eq!(cost["item"]["spend_micros"], "1");
        if hidden {
            assert_eq!(cost["parts"]["status"], "hidden");
            assert!(cost["parts"]["spend_micros"].is_null());
        } else {
            assert_eq!(cost["parts"]["spend_micros"], "28");
        }
        drop(guard);
    }
    state.db.drop().await.unwrap();
}
mod page_reads;

#[tokio::test]
async fn directed_comment_checks_version_and_never_retries_without_the_recipient() {
    for modern in [false, true] {
        let server = MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let person = Person::authenticated(&auth).unwrap();
        let mut ready = json!({"status":"ready"});
        if modern {
            ready["version"] = json!("1.0.0-draft.10");
        }
        Mock::given(path("/readyz"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ready))
            .expect(1)
            .mount(&server)
            .await;
        let resource = format!("/v1/workspaces/{WS}/work-items/{ITEM}/comments");
        Mock::given(method("POST"))
            .and(path(&resource))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(json!({"code":"invalid_request"})),
            )
            .expect(u64::from(modern))
            .mount(&server)
            .await;
        let action = json!({"kind":"comment","item":ITEM,"text":"For the next run","mentioned_agents":[AGENT]});
        let cached = operations::contract::available(&state).await;
        assert_eq!(cached, modern);
        let error = operations::change(
            &state,
            person,
            request_change(action.clone(), Uuid::new_v4()),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            if modern {
                operations::Error::Invalid
            } else {
                operations::Error::Changed
            }
        );
        let requests = server.received_requests().await.unwrap();
        assert!(requests[0].headers.get("authorization").is_none());
        if modern {
            assert_eq!(
                requests[1].body_json::<Value>().unwrap()["mentioned_agents"],
                json!([AGENT])
            );
            server.reset().await;
            Mock::given(path("/readyz"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"ready"})))
                .expect(1)
                .mount(&server)
                .await;
            assert!(!operations::contract::available(&state).await);
        }
        state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn comment_search_preserves_the_starting_comment_past_an_empty_page() {
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let start = "cmt_00000000000000000000000000";
    Mock::given(path("/readyz"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"status":"ready","version":"1.0.0"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let resource = format!("/v1/workspaces/{WS}/work-items/{ITEM}/comments");
    Mock::given(method("GET")).and(path(resource)).and(query_param("q","方向")).and(query_param("from_comment_id",start))
        .respond_with(|req:&wiremock::Request| {
            let data = if req.url.query_pairs().any(|(k,v)| k=="cursor" && v=="later") {
                json!({"items":[{"id":"cmt_00000000000000000000000001","author":{"type":"agent","id":AGENT},
                    "mentioned_agents":[AGENT],"text":"方向","created_at":"2026-12-28T04:00:00Z"}]})
            } else {json!({"items":[],"next_cursor":"later"})};
            ResponseTemplate::new(200).set_body_json(data)
        }).expect(2).mount(&server).await;
    let read = serde_json::from_value(
        json!({"workspace":WS,"view":"comments","item":ITEM,"q":" 方向 ","from_comment_id":start}),
    )
    .unwrap();
    let got = operations::read(&state, person, read).await.unwrap();
    assert_eq!(got["items"][0]["text"], "方向");
    assert_eq!(got["items"][0]["mentioned_agents"][0], AGENT);
    for view in ["work", "item", "agents"] {
        let bad = serde_json::from_value(
            json!({"workspace":WS,"view":view,"item":ITEM,"from_comment_id":start}),
        )
        .unwrap();
        assert_eq!(
            operations::read(&state, person, bad).await,
            Err(operations::Error::Invalid)
        );
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn work_changes_match_the_seen_revision_only_on_capable_services_and_never_retry() {
    for newer in [false, true] {
        let server = MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let person = Person::authenticated(&auth).unwrap();
        let version = if newer {
            "1.0.0-draft.10 4b6e66c671ba6644405fbf9e0d7ac9f6136dd6dd"
        } else {
            "1.0.0-draft.10 1cd818a"
        };
        Mock::given(path("/readyz"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-guild-version", version)
                    .set_body_json(json!({"status":"ready","version":"1.0.0-draft.10"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        for (op, action) in [
            (
                "assign",
                json!({"kind":"assign","item":ITEM,"assignee":AGENT,"revision":9}),
            ),
            ("start", json!({"kind":"start","item":ITEM,"revision":9})),
            (
                "close",
                json!({"kind":"cancel","item":ITEM,"reason":"Stop","revision":9}),
            ),
        ] {
            Mock::given(method("POST"))
                .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}/{op}")))
                .respond_with(
                    ResponseTemplate::new(412).set_body_json(json!({"code":"revision_mismatch"})),
                )
                .expect(1)
                .mount(&server)
                .await;
            assert_eq!(
                operations::change(&state, person, request_change(action, Uuid::new_v4())).await,
                Err(operations::Error::Changed)
            );
        }
        for req in server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST")
        {
            assert_eq!(
                req.headers.get("if-match").map(|v| v.to_str().unwrap()),
                newer.then_some("\"9\"")
            );
        }
        state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn readiness_rechecks_a_negative_after_a_minute_and_remembers_support() {
    let server = MockServer::start().await;
    let (state, _) = fixture(&server.uri()).await;
    let cache = &state.workspaces.as_ref().unwrap().contract;
    for modern in [false, true] {
        server.reset().await;
        let mut ready = json!({"status":"ready"});
        if modern {
            ready["version"] = json!("1.0.0");
        }
        Mock::given(path("/readyz"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ready))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(operations::contract::available(&state).await, modern);
        assert_eq!(operations::contract::available(&state).await, modern);
        cache.lock().await.as_mut().unwrap().0 -= std::time::Duration::from_secs(61);
        if modern {
            assert!(operations::contract::available(&state).await);
        }
        server.verify().await;
    }
    state.db.drop().await.unwrap();
}

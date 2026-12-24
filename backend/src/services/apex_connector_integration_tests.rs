//! Executable fake APEX/agency acceptance through the real HTTP router.
use crate::models::{
    provider_config::{COLLECTION_NAME as PROVIDERS, ProviderConfig},
    user::{COLLECTION_NAME as USERS, User, UserType},
    user_api_key::{COLLECTION_NAME as KEYS, UserApiKey},
    user_service::{COLLECTION_NAME as SERVICES, UserService},
};
use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
};
use mongodb::bson::{self, doc};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use uuid::Uuid;

#[derive(Clone, Default)]
struct Fake {
    jwks: Arc<Mutex<String>>,
    challenges: Arc<Mutex<HashMap<String, String>>>,
    client_id: Arc<Mutex<String>>,
    api_key: Arc<Mutex<String>>,
    redirect_url: Arc<Mutex<Option<String>>>,
    hold_exchange: Arc<AtomicBool>,
    exchange_entered: Arc<tokio::sync::Notify>,
    exchange_release: Arc<tokio::sync::Notify>,
    token_requests: Arc<AtomicUsize>,
    last_assertion: Arc<Mutex<Option<String>>>,
    valid_exchanges: Arc<AtomicUsize>,
    agency_hits: Arc<AtomicUsize>,
    assertion_jtis: Arc<Mutex<std::collections::HashSet<String>>>,
}
async fn authorize(
    State(fake): State<Fake>,
    Query(query): Query<HashMap<String, String>>,
) -> Redirect {
    assert!(
        query
            .get("code_challenge_method")
            .is_some_and(|v| v == "S256"),
        "PKCE S256 required"
    );
    let code = Uuid::new_v4().to_string();
    fake.challenges
        .lock()
        .unwrap()
        .insert(code.clone(), query["code_challenge"].clone());
    let callback = format!(
        "{}?code={}&state={}",
        query["redirect_uri"], code, query["state"]
    );
    Redirect::to(&callback)
}
async fn exchange(
    State(fake): State<Fake>,
    Form(params): Form<HashMap<String, String>>,
) -> axum::response::Response {
    fake.token_requests.fetch_add(1, Ordering::SeqCst);
    let jwks_url = fake.jwks.lock().unwrap().clone();
    let jwks: Value = reqwest::get(jwks_url).await.unwrap().json().await.unwrap();
    let Some(assertion) = params.get("client_assertion") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(header) = jsonwebtoken::decode_header(assertion) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(jwk) = jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kid"].as_str() == header.kid.as_deref())
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    assert!(
        jwk.get("d").is_none(),
        "Only public JWK material may be published"
    );
    let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(jwk.clone()).unwrap();
    let key = jsonwebtoken::DecodingKey::from_jwk(&jwk).unwrap();
    let client = fake.client_id.lock().unwrap().clone();
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES256);
    validation.set_issuer(&[&client]);
    validation.set_audience(&["https://fake-apex.example/token"]);
    let Ok(token) = jsonwebtoken::decode::<Value>(assertion, &key, &validation) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if token.claims["sub"].as_str() != Some(&client)
        || token.claims["exp"].as_i64().unwrap() - token.claims["iat"].as_i64().unwrap() > 300
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let jti = token.claims["jti"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(jti).unwrap().get_version_num(), 4);
    if !fake.assertion_jtis.lock().unwrap().insert(jti.to_owned()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(challenge) = params
        .get("code")
        .and_then(|c| fake.challenges.lock().unwrap().remove(c))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(verifier) = params.get("code_verifier") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if super::oauth_flow::generate_code_challenge(verifier) != challenge {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if params.contains_key("client_secret")
        || params.get("client_id") != Some(&client)
        || params.get("client_assertion_type").map(String::as_str)
            != Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if fake.hold_exchange.swap(false, Ordering::SeqCst) {
        fake.exchange_entered.notify_one();
        fake.exchange_release.notified().await;
    }
    *fake.last_assertion.lock().unwrap() = Some(assertion.clone());
    fake.valid_exchanges.fetch_add(1, Ordering::SeqCst);
    Json(json!({"access_token":"fake-apex-connection-token","token_type":"Bearer","expires_in":300,"scope":"cpf.read"})).into_response()
}
async fn agency(State(fake): State<Fake>, headers: HeaderMap) -> axum::response::Response {
    fake.agency_hits.fetch_add(1, Ordering::SeqCst);
    let api = fake.api_key.lock().unwrap().clone();
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer fake-apex-connection-token")
        || headers.get("x-apex-apikey").map(|v| v.as_bytes()) != Some(api.as_bytes())
        || headers.get_all("x-apex-apikey").iter().count() != 1
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(url) = fake.redirect_url.lock().unwrap().clone() {
        return (StatusCode::FOUND, [("location", url)]).into_response();
    }
    Json(json!({"validation":"ok","side_effects":false})).into_response()
}
async fn api(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    method: reqwest::Method,
    path: &str,
    body: Value,
) -> Value {
    let response = client
        .request(method, format!("{base}{path}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let result: Value = response.json().await.unwrap();
    assert!(
        status.is_success(),
        "NyxID fixture request failed: {} {} code {} message {}",
        path,
        status,
        result["error_code"],
        result["message"]
    );
    result
}

#[tokio::test]
async fn apex_router_connect_callback_jwks_and_credential_bound_dispatch() {
    crate::test_utils::init_test_audit_chain_hmac_key();
    let db = crate::test_utils::connect_transaction_test_database("apex_router").await;
    super::role_service::seed_system_roles(&db).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut config = crate::test_utils::test_app_config();
    config.base_url = base.clone();
    let state = crate::test_utils::test_app_state_with_config(db.clone(), config);
    let actor = Uuid::new_v4();
    let mut user = crate::test_utils::test_user(&actor.to_string(), UserType::Person);
    user.role_ids.push(
        super::role_service::get_platform_role_ids(&db)
            .await
            .unwrap()
            .admin,
    );
    db.collection::<User>(USERS).insert_one(user).await.unwrap();
    crate::test_utils::set_test_approval_preference(&db, &actor.to_string(), false).await;
    let token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &actor,
        "openid proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    let app = Router::new()
        .merge(public)
        .merge(private)
        .with_state(state.clone());
    let serving = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let fake = Fake::default();
    *fake.client_id.lock().unwrap() = "fake-apex-client".into();
    *fake.api_key.lock().unwrap() = "fake-apex-application-key".into();
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", upstream.local_addr().unwrap());
    let fake_app = Router::new()
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(exchange))
        .route("/cpf/validate", get(agency))
        .route("/iras/validate", get(agency))
        .route("/v1/validate", get(agency))
        .route("/submit", post(agency))
        .with_state(fake.clone());
    let upstream_task = tokio::spawn(async move {
        axum::serve(upstream, fake_app).await.unwrap();
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let provider=api(&client,&base,&token,reqwest::Method::POST,"/api/v1/providers",json!({"name":"Fake APEX","slug":"fake-apex","provider_type":"oauth2","credential_mode":"user","authorization_url":format!("{origin}/oauth/authorize"),"token_url":format!("{origin}/oauth/token"),"supports_pkce":true,"default_scopes":[]})).await;
    let provider_id = provider["id"].as_str().unwrap();
    *fake.jwks.lock().unwrap() = format!("{base}/.well-known/apex/{provider_id}/jwks.json");
    let jwks_url = fake.jwks.lock().unwrap().clone();
    // Import the prepared identity on an existing generic disabled row, without replacing its UUID.
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"is_active":false}),
    )
    .await;
    // Profile-first setup must remain keyless until the prepared key is imported.
    let keyless = api(
        &client, &base, &token, reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"credential_mode":"admin","token_endpoint_auth_method":"private_key_jwt","apex_profile":{"environment":"sandbox","resources":[]}}),
    ).await;
    assert_eq!(keyless["has_client_signing_key"], false);
    assert_eq!(keyless["client_assertion"]["public_jwks"], json!([]));
    assert_eq!(keyless["apex_setup"]["current_kid"], Value::Null);
    assert_eq!(
        client.get(&jwks_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    use p256::pkcs8::{EncodePrivateKey, LineEnding};
    let imported_key = p256::SecretKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let imported_pem = imported_key.to_pkcs8_pem(LineEnding::LF).unwrap();
    let expected_kid = super::client_assertion_service::public_jwk(&imported_key)["kid"]
        .as_str()
        .unwrap()
        .to_owned();
    let bootstrap = api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"client_signing_key_pem":imported_pem.as_str(),"expected_signing_kid":expected_kid}),
    )
    .await;
    assert!(!bootstrap["has_oauth_config"].as_bool().unwrap());
    assert_eq!(bootstrap["apex_setup"]["jwks_published"], false);
    assert_eq!(bootstrap["apex_setup"]["current_kid"], expected_kid);
    assert!(
        !serde_json::to_string(&bootstrap)
            .unwrap()
            .contains(imported_pem.lines().nth(1).unwrap())
    );
    assert_eq!(
        client.get(&jwks_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let enabled = api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"is_active":true}),
    )
    .await;
    assert_eq!(enabled["apex_setup"]["jwks_published"], true);
    assert_eq!(enabled["apex_setup"]["oauth_ready"], false);
    let incomplete = client
        .get(format!(
            "{base}/api/v1/providers/{provider_id}/connect/oauth"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(!incomplete.status().is_success());
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), 0);
    let bootstrap_keys: Value = client
        .get(&jwks_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bootstrap_keys["keys"].as_array().unwrap().len(), 1);
    assert_eq!(bootstrap_keys["keys"][0]["kid"], expected_kid);
    assert!(bootstrap_keys["keys"][0].get("d").is_none());
    let mut catalogs = Vec::new();
    for (slug, name, path) in [
        ("fake-cpf", "CPF fake validation", "/cpf/validate"),
        ("fake-iras", "IRAS fake validation", "/iras/validate"),
    ] {
        let service=api(&client,&base,&token,reqwest::Method::POST,"/api/v1/services",json!({"name":name,"slug":slug,"service_type":"http","base_url":origin,"auth_method":"bearer","auth_key_name":"Authorization","service_category":"connection","provider_config_id":provider_id,"proxy_operation_policy":{"rules":[{"method":"GET","path_template":path}]}})).await;
        catalogs.push(service["id"].as_str().unwrap().to_owned());
    }
    let profile = json!({"environment":"sandbox","resource_origin":origin,"resources":[{"catalog_service_id":catalogs[0],"sandbox_get_paths":["/cpf/validate"],"default_scopes":["cpf.read"],"allowed_scopes":["cpf.read","cpf.extra"]},{"catalog_service_id":catalogs[1],"sandbox_get_paths":["/iras/validate"],"allowed_scopes":["iras.read"]}],"token_lifetime_secs":300});
    // Registration order: import and publish JWKS BEFORE a client ID/API key exists.
    let configured=api(&client,&base,&token,reqwest::Method::PUT,&format!("/api/v1/providers/{provider_id}"),json!({"credential_mode":"admin","token_endpoint_auth_method":"private_key_jwt","apex_profile":profile,"client_assertion":{"audience":"https://fake-apex.example/token"}})).await;
    assert!(!configured["has_oauth_config"].as_bool().unwrap());
    let published: Value = client
        .get(&jwks_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(published["keys"].as_array().unwrap().len(), 1);
    assert!(published["keys"][0].get("d").is_none());
    let ready = api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"client_id":"fake-apex-client","apex_api_key":"fake-apex-application-key"}),
    )
    .await;
    assert_eq!(ready["apex_setup"]["oauth_ready"], true);
    assert_eq!(ready["apex_setup"]["client_id_present"], true);
    assert_eq!(ready["apex_setup"]["app_api_key_present"], true);
    assert_eq!(ready["apex_setup"]["resource_count"], 2);
    assert_eq!(ready["apex_setup"]["sandbox_get_count"], 2);
    let encrypted_provider = db
        .collection::<ProviderConfig>(PROVIDERS)
        .find_one(doc! {"_id":provider_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        encrypted_provider
            .secret_context_versions
            .get("apex_api_key_encrypted"),
        Some(&3)
    );
    assert_eq!(
        encrypted_provider
            .secret_context_versions
            .get("client_signing_key_encrypted"),
        Some(&3)
    );
    let mut transplant = encrypted_provider.clone();
    transplant.id = Uuid::new_v4().to_string();
    assert!(
        super::credential_record_service::CredentialRecord::provider(&transplant)
            .text(
                &state.encryption_keys,
                "apex_api_key_encrypted",
                transplant.apex_api_key_encrypted.as_ref().unwrap()
            )
            .await
            .is_err()
    );
    let mut legacy_keys = crate::test_utils::test_encryption_keys();
    legacy_keys.set_contextual_record_writes(false);
    assert!(
        super::apex_oauth_service::configure_update(
            &db,
            &legacy_keys,
            &encrypted_provider,
            &super::provider_service::ProviderUpdateInput {
                apex_api_key: Some("fake-key".to_owned().into()),
                ..Default::default()
            },
            &mut doc! {},
            &mut doc! {}
        )
        .await
        .is_err()
    );
    // A real Operator + Catalog Manager keeps descriptive editing, with no app authority.
    let manager = Uuid::new_v4();
    let mut manager_user = crate::test_utils::test_user(&manager.to_string(), UserType::Person);
    let manager_role = db
        .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
        .find_one(doc! {"slug":crate::models::role::CATALOG_MANAGER_ROLE_SLUG})
        .await
        .unwrap()
        .unwrap();
    manager_user.role_ids.extend([
        super::role_service::get_platform_role_ids(&db)
            .await
            .unwrap()
            .operator,
        manager_role.id,
    ]);
    db.collection::<User>(USERS)
        .insert_one(manager_user)
        .await
        .unwrap();
    let manager_token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &manager,
        "openid",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    api(
        &client,
        &base,
        &manager_token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"description":"Catalog Manager descriptive control"}),
    )
    .await;
    let before_manager = super::provider_service::get_provider(&db, provider_id)
        .await
        .unwrap();
    for forbidden in [
        json!({"client_assertion":{"audience":"https://fake-apex.example/token"}}),
        json!({"client_signing_key_pem":imported_pem.as_str(),"expected_signing_kid":expected_kid}),
        json!({"apex_profile":profile}),
        json!({"apex_api_key":"fake-forbidden-manager-key"}),
        json!({"rotate_apex_signing_key":true}),
        json!({"retire_apex_previous_keys":true}),
        json!({"client_id":"fake-forbidden-manager-client"}),
        json!({"token_request_encoding":"json"}),
    ] {
        let denied = client
            .put(format!("{base}/api/v1/providers/{provider_id}"))
            .bearer_auth(&manager_token)
            .json(&forbidden)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    }
    let after_manager = super::provider_service::get_provider(&db, provider_id)
        .await
        .unwrap();
    assert!(
        before_manager.apex_profile == after_manager.apex_profile
            && before_manager.client_id_encrypted == after_manager.client_id_encrypted
            && before_manager.apex_api_key_encrypted == after_manager.apex_api_key_encrypted
            && before_manager.client_signing_key_encrypted
                == after_manager.client_signing_key_encrypted,
        "Manager refusals must preserve the managed application bundle"
    );
    let key = api(
        &client,
        &base,
        &token,
        reqwest::Method::POST,
        "/api/v1/keys",
        json!({"service_slug":"fake-cpf","label":"Fake employer one"}),
    )
    .await;
    let key_id = key["api_key_id"].as_str().unwrap();
    let service_id = key["id"].as_str().unwrap();
    let launch = client
        .get(format!(
            "{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={key_id}"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(launch.status().is_success(), "OAuth launch must succeed");
    let cookie = launch
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let launch: Value = launch.json().await.unwrap();
    let auth_url = launch["authorization_url"].as_str().unwrap();
    assert_eq!(
        url::Url::parse(auth_url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "scope")
            .unwrap()
            .1,
        "cpf.read"
    );
    let catalog_view: Value = client
        .get(format!("{base}/api/v1/catalog/fake-cpf"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(catalog_view["default_scopes"], json!(["cpf.read"]));
    let consent = client.get(auth_url).send().await.unwrap();
    let callback = consent.headers()["location"].to_str().unwrap().to_owned();
    // Cosmetic provider edits do not invalidate an auth-bundle revision.
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"description":"Fake contract test"}),
    )
    .await;
    let completed = client
        .get(&callback)
        .bearer_auth(&token)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert!(
        completed.status().is_redirection(),
        "callback must complete through normal handler"
    );
    let stored = db
        .collection::<UserApiKey>(KEYS)
        .find_one(doc! {"_id":key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.status, "active");
    assert!(stored.expires_at.is_some());
    assert_eq!(
        stored
            .oauth_app_observation
            .as_ref()
            .unwrap()
            .issuing_app
            .as_ref()
            .unwrap()
            .catalog_service_id
            .as_deref(),
        Some(catalogs[0].as_str())
    );
    assert_eq!(
        db.collection::<bson::Document>(crate::models::user_provider_token::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(fake.valid_exchanges.load(Ordering::SeqCst), 1);
    client
        .get(&callback)
        .bearer_auth(&token)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        fake.valid_exchanges.load(Ordering::SeqCst),
        1,
        "callback replay must not exchange again"
    );
    assert_eq!(
        fake.token_requests.load(Ordering::SeqCst),
        1,
        "replay must make zero token requests"
    );
    // Ordinary credential consumers cannot extract this managed bearer.
    assert!(
        super::credential_record_service::CredentialRecord::key(&stored)
            .text(
                &state.encryption_keys,
                "access_token_encrypted",
                stored.access_token_encrypted.as_ref().unwrap()
            )
            .await
            .is_err()
    );
    assert!(
        super::user_token_service::get_active_token(
            &db,
            &state.encryption_keys,
            &actor.to_string(),
            provider_id,
            None
        )
        .await
        .is_err()
    );
    let response = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&token)
        .header("x-apex-apikey", "caller-attempt")
        .send()
        .await
        .unwrap();
    let response_status = response.status();
    let response_body: Value = response.json().await.unwrap();
    assert!(
        response_status.is_success(),
        "Admitted sandbox validation failed: status {}, code {}, message {}",
        response_status,
        response_body["error_code"],
        response_body["message"]
    );
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), 1);
    for (method, path) in [
        (reqwest::Method::GET, "iras/validate"),
        (reqwest::Method::POST, "submit"),
        (reqwest::Method::GET, "cpf/validate?other=1"),
    ] {
        let response = client
            .request(method, format!("{base}/api/v1/proxy/s/fake-cpf/{path}"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert!(
            !response.status().is_success(),
            "unsupported operation must be refused"
        );
    }
    assert_eq!(
        fake.agency_hits.load(Ordering::SeqCst),
        1,
        "refusals must have zero egress"
    );
    let cross_scope=client.get(format!("{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={key_id}&scope_override=iras.read")).bearer_auth(&token).send().await.unwrap();
    assert!(!cross_scope.status().is_success());
    let other = Uuid::new_v4();
    db.collection::<User>(USERS)
        .insert_one(crate::test_utils::test_user(
            &other.to_string(),
            UserType::Person,
        ))
        .await
        .unwrap();
    let other_token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &other,
        "openid proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let wrong_owner = client
        .get(format!(
            "{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={key_id}"
        ))
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert!(!wrong_owner.status().is_success());
    let other_proxy = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert!(!other_proxy.status().is_success());
    let blocked_header=client.put(format!("{base}/api/v1/services/{}",catalogs[0])).bearer_auth(&token).json(&json!({"default_request_headers":[{"name":"x-apex-apikey","value":"fake-override","sensitive":true}]})).send().await.unwrap();
    assert!(!blocked_header.status().is_success());
    let platform=client.post(format!("{base}/api/v1/keys")).bearer_auth(&token).json(&json!({"service_slug":"fake-cpf","label":"blocked shared token","use_platform_key":true})).send().await.unwrap();
    assert!(!platform.status().is_success());
    let ws = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&token)
        .header("upgrade", "websocket")
        .header("connection", "upgrade")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    assert!(!ws.status().is_success());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), 1);
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), 1);
    let no_grants=api(&client,&base,&token,reqwest::Method::POST,"/api/v1/api-keys",json!({"name":"fake scoped agent","scopes":"proxy","allow_all_services":false,"allowed_service_ids":[]})).await;
    let agent_denied = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(no_grants["full_key"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert!(!agent_denied.status().is_success());
    let prior_service = db
        .collection::<UserService>(SERVICES)
        .find_one(doc! {"_id":service_id})
        .await
        .unwrap()
        .unwrap();
    db.collection::<UserService>(SERVICES)
        .update_one(
            doc! {"_id":service_id},
            doc! {"$set":{"node_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    let node_denied = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(!node_denied.status().is_success());
    db.collection::<UserService>(SERVICES)
        .replace_one(doc! {"_id":service_id}, &prior_service)
        .await
        .unwrap();
    for auth_only in [true, false] {
        let mut narrowed = profile.clone();
        if auth_only {
            narrowed["resources"][0]["sandbox_get_paths"] = json!([]);
        } else {
            narrowed["environment"] = json!("production");
        }
        api(
            &client,
            &base,
            &token,
            reqwest::Method::PUT,
            &format!("/api/v1/providers/{provider_id}"),
            json!({"apex_profile":narrowed}),
        )
        .await;
        let denied = client
            .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert!(!denied.status().is_success());
    }
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"apex_profile":profile}),
    )
    .await;
    let clear = client
        .put(format!("{base}/api/v1/providers/{provider_id}"))
        .bearer_auth(&token)
        .json(&json!({"clear_client_credentials":true}))
        .send()
        .await
        .unwrap();
    assert!(!clear.status().is_success());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), 1);
    // Same-client app-key rotation preserves consent and binds the successor key.
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"apex_api_key":"fake-apex-successor-key","rotate_apex_signing_key":true}),
    )
    .await;
    *fake.api_key.lock().unwrap() = "fake-apex-successor-key".into();
    let response = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), 2);
    let published: Value = client
        .get(&jwks_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(published["keys"].as_array().unwrap().len(), 2);
    let login: Value = client
        .get(format!("{base}/.well-known/jwks.json"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(published["keys"].as_array().unwrap().iter().all(|a| {
        login["keys"]
            .as_array()
            .unwrap()
            .iter()
            .all(|k| k["kid"] != a["kid"])
    }));
    // Hosted connect uses the same provisioning/launch/callback implementation for a sibling.
    let hosted = api(
        &client,
        &base,
        &token,
        reqwest::Method::POST,
        "/api/v1/connect-links",
        json!({"service_slug":"fake-cpf","label":"Fake employer two"}),
    )
    .await;
    let hosted_url = url::Url::parse(hosted["connect_url"].as_str().unwrap()).unwrap();
    let raw_link = hosted_url
        .query_pairs()
        .find(|(k, _)| k == "token")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| {
            hosted_url
                .path_segments()
                .unwrap()
                .next_back()
                .unwrap()
                .to_owned()
        });
    let wrong_human = client
        .post(format!("{base}/api/v1/connect-links/complete"))
        .bearer_auth(&other_token)
        .json(&json!({"token":raw_link}))
        .send()
        .await
        .unwrap();
    assert!(!wrong_human.status().is_success());
    let hosted_launch = client
        .post(format!("{base}/api/v1/connect-links/complete"))
        .bearer_auth(&token)
        .json(&json!({"token":raw_link}))
        .send()
        .await
        .unwrap();
    assert!(
        hosted_launch.status().is_success(),
        "hosted completion must launch OAuth"
    );
    let hosted_cookie = hosted_launch
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let hosted_body: Value = hosted_launch.json().await.unwrap();
    assert_eq!(
        url::Url::parse(hosted_body["authorization_url"].as_str().unwrap())
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "scope")
            .unwrap()
            .1,
        "cpf.read"
    );
    let authorize = client
        .get(hosted_body["authorization_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    let hosted_callback = authorize.headers()["location"].to_str().unwrap().to_owned();
    client
        .get(hosted_callback)
        .bearer_auth(&token)
        .header("cookie", hosted_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(fake.valid_exchanges.load(Ordering::SeqCst), 2);
    let sibling=db.collection::<UserService>(SERVICES).find_one(doc!{"user_id":actor.to_string(),"_id":{"$ne":service_id},"catalog_service_id":&catalogs[0],"is_active":true}).await.unwrap().unwrap();
    // A well-formed ES256 assertion with a corrupted signature must fail crypto verification.
    use base64::Engine;
    let signed = fake.last_assertion.lock().unwrap().clone().unwrap();
    let mut parts = signed.split('.').map(str::to_owned).collect::<Vec<_>>();
    let mut signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&parts[2])
        .unwrap();
    signature[0] ^= 1;
    parts[2] = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature);
    let invalid_sig = client
        .post(format!("{origin}/oauth/token"))
        .form(&[("client_assertion", parts.join("."))])
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_sig.status(), StatusCode::UNAUTHORIZED);
    // A separately valid freshly signed assertion cannot compensate for a wrong PKCE verifier.
    fake.challenges.lock().unwrap().insert(
        "fake-wrong-pkce-code".into(),
        super::oauth_flow::generate_code_challenge("correct-verifier"),
    );
    let current = super::provider_service::get_provider(&db, provider_id)
        .await
        .unwrap();
    let creds = super::user_credentials_service::resolve_platform_oauth_credentials(
        &state.encryption_keys,
        &current,
    )
    .await
    .unwrap();
    let wrong_pkce = super::oauth_client_auth::token_request(
        &current,
        &creds,
        &format!("{origin}/oauth/token"),
        &[
            ("grant_type".into(), "authorization_code".into()),
            ("code".into(), "fake-wrong-pkce-code".into()),
            ("code_verifier".into(), "wrong-verifier".into()),
        ],
    )
    .unwrap()
    .send()
    .await
    .unwrap();
    assert_eq!(wrong_pkce.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fake.valid_exchanges.load(Ordering::SeqCst), 2);
    let token_requests = fake.token_requests.load(Ordering::SeqCst);
    // Expiry without refresh requests reconnect and does not contact either fake endpoint.
    db.collection::<UserApiKey>(KEYS).update_one(doc!{"_id":key_id},doc!{"$set":{"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
    let expired = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(!expired.status().is_success());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), 2);
    assert_eq!(fake.valid_exchanges.load(Ordering::SeqCst), 2);
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), token_requests);
    let sibling_response = client
        .get(format!(
            "{base}/api/v1/proxy/s/{}/cpf/validate",
            sibling.slug
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(sibling_response.status().is_success());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), 3);
    let attacker = wiremock::MockServer::start().await;
    *fake.redirect_url.lock().unwrap() = Some(format!("{}/stolen", attacker.uri()));
    let redirected = client
        .get(format!(
            "{base}/api/v1/proxy/s/{}/cpf/validate",
            sibling.slug
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(redirected.status().is_redirection());
    assert!(
        attacker.received_requests().await.unwrap().is_empty(),
        "APEX redirect must never forward credentials"
    );
    *fake.redirect_url.lock().unwrap() = None;
    let hits_after_redirect = fake.agency_hits.load(Ordering::SeqCst);
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/keys/{}", sibling.id),
        json!({"is_active":false}),
    )
    .await;
    let disabled = client
        .get(format!(
            "{base}/api/v1/proxy/s/{}/cpf/validate",
            sibling.slug
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(!disabled.status().is_success());
    let deleted = client
        .delete(format!("{base}/api/v1/keys/{}", sibling.id))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), token_requests);
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), hits_after_redirect);
    // Hold a real code exchange while an Admin rotates the application bundle.
    let raced = api(
        &client,
        &base,
        &token,
        reqwest::Method::POST,
        "/api/v1/keys",
        json!({"service_slug":"fake-cpf","label":"Fake raced consent"}),
    )
    .await;
    let raced_key = raced["api_key_id"].as_str().unwrap();
    let raced_launch=client.get(format!("{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={raced_key}&scope_override=cpf.read")).bearer_auth(&token).send().await.unwrap();
    assert!(raced_launch.status().is_success());
    let raced_cookie = raced_launch.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let raced_body: Value = raced_launch.json().await.unwrap();
    let raced_consent = client
        .get(raced_body["authorization_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    let raced_callback = raced_consent.headers()["location"]
        .to_str()
        .unwrap()
        .to_owned();
    fake.hold_exchange.store(true, Ordering::SeqCst);
    let raced_client = client.clone();
    let raced_token = token.clone();
    let completing = tokio::spawn(async move {
        raced_client
            .get(raced_callback)
            .bearer_auth(raced_token)
            .header("cookie", raced_cookie)
            .send()
            .await
            .unwrap()
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        fake.exchange_entered.notified(),
    )
    .await
    .unwrap();
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"apex_api_key":"fake-concurrent-key"}),
    )
    .await;
    *fake.api_key.lock().unwrap() = "fake-concurrent-key".into();
    fake.exchange_release.notify_one();
    completing.await.unwrap();
    let rejected = db
        .collection::<UserApiKey>(KEYS)
        .find_one(doc! {"_id":raced_key})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(rejected.status, "active");
    assert!(rejected.access_token_encrypted.is_none());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), hits_after_redirect);
    assert_eq!(
        fake.token_requests.load(Ordering::SeqCst),
        token_requests + 1
    );
    // Wrong-client metadata cannot be repaired by an app-key rotation.
    api(
        &client,
        &base,
        &token,
        reqwest::Method::PUT,
        &format!("/api/v1/providers/{provider_id}"),
        json!({"client_id":"fake-different-client"}),
    )
    .await;
    db.collection::<UserApiKey>(KEYS).update_one(doc!{"_id":key_id},doc!{"$set":{"status":"active","expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::minutes(5))}}).await.unwrap();
    let mismatch = client
        .get(format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(!mismatch.status().is_success());
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), hits_after_redirect);
    // No accepted tampered assertion: the fake performs real crypto validation.
    let tampered = client
        .post(format!("{origin}/oauth/token"))
        .form(&[("client_assertion", "tampered")])
        .send()
        .await
        .unwrap();
    assert_eq!(tampered.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(fake.valid_exchanges.load(Ordering::SeqCst), 3);
    assert!(
        db.collection::<UserService>(SERVICES)
            .find_one(doc! {"_id":service_id})
            .await
            .unwrap()
            .is_some()
    );
    // Run the additional C2 cases in a separate boxed future; retain the CI stack bound.
    Box::pin(c2_router_regressions(
        &state,
        &client,
        &base,
        &token,
        &actor.to_string(),
        provider_id,
        key_id,
        service_id,
        &origin,
        &fake,
    ))
    .await;
    let audit_rows = db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {})
        .await
        .unwrap();
    use futures::TryStreamExt;
    let audit_rows: Vec<bson::Document> = audit_rows.try_collect().await.unwrap();
    assert!(!format!("{audit_rows:?}").contains(imported_pem.lines().nth(1).unwrap()));
    serving.abort();
    upstream_task.abort();
    crate::test_utils::drop_test_database(&db).await;
}

#[allow(clippy::too_many_arguments)]
async fn c2_router_regressions(
    state: &crate::AppState,
    client: &reqwest::Client,
    base: &str,
    token: &str,
    actor: &str,
    provider_id: &str,
    key_id: &str,
    service_id: &str,
    origin: &str,
    fake: &Fake,
) {
    let db = &state.db;
    let provider_path = format!("/api/v1/providers/{provider_id}");
    let current = super::provider_service::get_provider(db, provider_id)
        .await
        .unwrap();
    let mut profile = serde_json::to_value(current.apex_profile.unwrap()).unwrap();
    profile["refresh_supported"] = json!(true);
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"client_id":"fake-apex-client","apex_profile":profile}),
    )
    .await;
    // Reuse the first consent, whose client identity is unchanged, with no refresh token.
    db.collection::<UserApiKey>(KEYS).update_one(doc!{"_id":key_id},doc!{"$set":{"status":"active","expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::seconds(300))},"$unset":{"refresh_token_encrypted":""}}).await.unwrap();
    let before_tokens = fake.token_requests.load(Ordering::SeqCst);
    let before_hits = fake.agency_hits.load(Ordering::SeqCst);
    let direct = format!("{base}/api/v1/proxy/s/fake-cpf/cpf/validate");
    let response = client.get(&direct).bearer_auth(token).send().await.unwrap();
    assert!(
        response.status().is_success(),
        "refresh opt-in without a refresh token keeps the unexpired bearer usable"
    );
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 1);
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
    db.collection::<UserApiKey>(KEYS).update_one(doc!{"_id":key_id},doc!{"$set":{"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
    assert!(
        !client
            .get(&direct)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let expired = db
        .collection::<UserApiKey>(KEYS)
        .find_one(doc! {"_id":key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(expired.status, "expired");
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 1);
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
    db.collection::<UserApiKey>(KEYS).update_one(doc!{"_id":key_id},doc!{"$set":{"status":"active","expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::seconds(300))}}).await.unwrap();
    // Resource defaults precede additive scopes and explicit replacement semantics.
    for (suffix, expected) in [
        ("", "cpf.read"),
        ("&scope=cpf.extra", "cpf.read cpf.extra"),
        ("&scope_override=cpf.extra", "cpf.extra"),
    ] {
        let launch = client
            .get(format!(
                "{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={key_id}{suffix}"
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(launch.status().is_success());
        let launch: Value = launch.json().await.unwrap();
        assert_eq!(
            url::Url::parse(launch["authorization_url"].as_str().unwrap())
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "scope")
                .unwrap()
                .1,
            expected
        );
    }
    assert!(!client.get(format!("{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={key_id}&scope=iras.read")).bearer_auth(token).send().await.unwrap().status().is_success());
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
    // A due key with an actual stored refresh token must not decrypt or call a disabled provider.
    let encrypted = super::credential_record_service::encrypt(
        &state.encryption_keys,
        KEYS,
        key_id,
        actor,
        "refresh_token_encrypted",
        b"fake-c2-refresh-token",
    )
    .await
    .unwrap();
    db.collection::<bson::Document>(KEYS).update_one(doc!{"_id":key_id},doc!{"$set":{"refresh_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:encrypted.clone()},"secret_context_versions.refresh_token_encrypted":3,"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::seconds(60))}}).await.unwrap();
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"is_active":false}),
    )
    .await;
    let sweep = super::user_token_service::refresh_expiring_oauth_keys(
        db,
        &state.encryption_keys,
        chrono::Duration::minutes(5),
        None,
    )
    .await
    .unwrap();
    assert!(sweep.considered >= 1);
    assert!(
        !client
            .get(&direct)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 1);
    let unchanged = db
        .collection::<UserApiKey>(KEYS)
        .find_one(doc! {"_id":key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        unchanged.refresh_token_encrypted.as_deref(),
        Some(encrypted.as_slice())
    );
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"is_active":true}),
    )
    .await;
    // Even database-seeded plaintext endpoint corruption refuses launch and refresh before egress.
    db.collection::<ProviderConfig>(PROVIDERS)
        .update_one(
            doc! {"_id":provider_id},
            doc! {"$set":{"token_url":"http://fixture.example/plaintext"}},
        )
        .await
        .unwrap();
    assert!(
        !client
            .get(format!(
                "{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={key_id}"
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(matches!(
        super::user_token_service::refresh_user_api_key_in_place(
            db,
            &state.encryption_keys,
            &unchanged,
            None
        )
        .await,
        Err(crate::errors::AppError::ValidationError(_))
    ));
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
    db.collection::<ProviderConfig>(PROVIDERS)
        .update_one(
            doc! {"_id":provider_id},
            doc! {"$set":{"token_url":format!("{origin}/oauth/token")}},
        )
        .await
        .unwrap();
    db.collection::<bson::Document>(KEYS).update_one(doc!{"_id":key_id},doc!{"$unset":{"refresh_token_encrypted":"","secret_context_versions.refresh_token_encrypted":""}}).await.unwrap();
    // Standard catalog base path: policy is relative; the APEX contract is the full wire path.
    let service = db
        .collection::<UserService>(SERVICES)
        .find_one(doc! {"_id":service_id})
        .await
        .unwrap()
        .unwrap();
    let catalog_id = service.catalog_service_id.as_deref().unwrap();
    let catalogs =
        db.collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME);
    let endpoints = db.collection::<bson::Document>(crate::models::user_endpoint::COLLECTION_NAME);
    let base_url = format!("{origin}/v1");
    catalogs.update_one(doc!{"_id":catalog_id},doc!{"$set":{"base_url":&base_url,"proxy_operation_policy":{"rules":[{"method":"GET","path_template":"/validate"}]}}}).await.unwrap();
    endpoints
        .update_one(
            doc! {"_id":&service.endpoint_id},
            doc! {"$set":{"url":&base_url}},
        )
        .await
        .unwrap();
    profile["resources"][0]["sandbox_get_paths"] = json!(["/v1/validate"]);
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"apex_profile":profile}),
    )
    .await;
    let prefixed = format!("{base}/api/v1/proxy/s/fake-cpf/validate");
    assert!(
        client
            .get(&prefixed)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 2);
    profile["resources"][0]["sandbox_get_paths"] = json!(["/validate"]);
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"apex_profile":profile}),
    )
    .await;
    assert!(
        !client
            .get(&prefixed)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    profile["resources"][0]["sandbox_get_paths"] = json!(["/v1/validate"]);
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"apex_profile":profile}),
    )
    .await;
    catalogs
        .update_one(
            doc! {"_id":catalog_id},
            doc! {"$set":{"base_url":format!("{origin}/v10")}},
        )
        .await
        .unwrap();
    assert!(
        !client
            .get(&prefixed)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 2);
    // Restore ordinary fixture routing and establish a second real consent for the pool refusal.
    catalogs.update_one(doc!{"_id":catalog_id},doc!{"$set":{"base_url":origin,"proxy_operation_policy":{"rules":[{"method":"GET","path_template":"/cpf/validate"}]}}}).await.unwrap();
    endpoints
        .update_one(
            doc! {"_id":&service.endpoint_id},
            doc! {"$set":{"url":origin}},
        )
        .await
        .unwrap();
    profile["resources"][0]["sandbox_get_paths"] = json!(["/cpf/validate"]);
    api(
        client,
        base,
        token,
        reqwest::Method::PUT,
        &provider_path,
        json!({"apex_profile":profile}),
    )
    .await;
    let second = api(
        client,
        base,
        token,
        reqwest::Method::POST,
        "/api/v1/keys",
        json!({"service_slug":"fake-cpf","label":"Fake C2 pool member"}),
    )
    .await;
    let second_id = second["id"].as_str().unwrap();
    let second_key = second["api_key_id"].as_str().unwrap();
    let launch = client
        .get(format!(
            "{base}/api/v1/providers/{provider_id}/connect/oauth?key_id={second_key}"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert!(launch.status().is_success());
    let cookie = launch.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let launch: Value = launch.json().await.unwrap();
    let consent = client
        .get(launch["authorization_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert!(
        client
            .get(consent.headers()["location"].to_str().unwrap())
            .bearer_auth(token)
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status()
            .is_redirection()
    );
    let before_tokens = fake.token_requests.load(Ordering::SeqCst);
    let member = |id: &str| serde_json::from_value(json!({"user_service_id":id})).unwrap();
    let input = || super::service_pool_service::CreatePoolInput {
        slug: "fake-c2-pool".into(),
        name: "Fake C2 pool".into(),
        description: None,
        strategy: crate::models::service_pool::PoolStrategy::Priority,
        tier_balance: Default::default(),
        member_contract: Default::default(),
        failover: Some(Default::default()),
        members: vec![member(service_id), member(second_id)],
        is_active: Some(true),
    };
    assert!(
        super::service_pool_service::create_pool(db, actor, input())
            .await
            .is_err()
    );
    // A pool legitimately created before APEX activation is equally closed afterward.
    let raw_provider = db
        .collection::<bson::Document>(PROVIDERS)
        .find_one(doc! {"_id":provider_id})
        .await
        .unwrap()
        .unwrap();
    db.collection::<bson::Document>(PROVIDERS)
        .update_one(
            doc! {"_id":provider_id},
            doc! {"$unset":{"apex_profile":""}},
        )
        .await
        .unwrap();
    let key_rows = db.collection::<bson::Document>(KEYS);
    let first_row = key_rows
        .find_one(doc! {"_id":key_id})
        .await
        .unwrap()
        .unwrap();
    let second_row = key_rows
        .find_one(doc! {"_id":second_key})
        .await
        .unwrap()
        .unwrap();
    key_rows
        .update_many(
            doc! {"_id":{"$in":[key_id,second_key]}},
            doc! {"$unset":{"oauth_app_observation":""}},
        )
        .await
        .unwrap();
    let pool = super::service_pool_service::create_pool(db, actor, input())
        .await
        .unwrap();
    key_rows
        .replace_one(doc! {"_id":key_id}, first_row)
        .await
        .unwrap();
    key_rows
        .replace_one(doc! {"_id":second_key}, second_row)
        .await
        .unwrap();
    db.collection::<bson::Document>(PROVIDERS)
        .replace_one(doc! {"_id":provider_id}, raw_provider)
        .await
        .unwrap();
    assert!(
        !client
            .get(format!("{base}/api/v1/proxy/s/{}/cpf/validate", pool.slug))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    // Also cover the legacy round-robin resolver, with the same two active members.
    db.collection::<bson::Document>(crate::models::service_pool::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&pool.id},
            doc! {"$set":{"strategy":"round_robin"},"$unset":{"failover":""}},
        )
        .await
        .unwrap();
    assert!(
        super::service_pool_service::resolve_member(db, actor, &pool.slug)
            .await
            .is_err()
    );
    assert!(
        !client
            .get(format!("{base}/api/v1/proxy/s/{}/cpf/validate", pool.slug))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 2);
    assert!(
        client
            .get(&direct)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(fake.agency_hits.load(Ordering::SeqCst), before_hits + 3);
    assert_eq!(fake.token_requests.load(Ordering::SeqCst), before_tokens);
}

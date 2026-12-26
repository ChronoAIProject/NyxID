use super::*;
use serde_json::json;

const OLD: &str = "https://old.example";
const NEW: &str = "https://new.example";
/// The only address that announces itself as issuer.
const ISSUER: &str = "https://auth.example";

async fn fixture(broker: bool) -> (AppState, String, String, String) {
    let db = crate::test_utils::connect_transaction_test_database("two_issuers").await;
    let mut state = test_app_state(db.clone());
    state.config.base_url = NEW.into();
    state.config.jwt_issuer = OLD.into();
    state.config.domain_aliases.base_urls = vec![OLD.into(), ISSUER.into()];
    state.config.domain_aliases.issuer_url = Some(ISSUER.into());
    state.config.domain_aliases.jwt_audience = Some(OLD.into());
    let user = Uuid::new_v4().to_string();
    let client = Uuid::new_v4().to_string();
    let mut scope = "openid profile offline_access proxy".to_owned();
    if broker {
        scope.push(' ');
        scope.push_str(BROKER_BINDING_SCOPE);
    }
    insert_person_user(&db, &user).await;
    insert_public_client(&db, &client, &scope).await;
    (state, client, user, scope)
}

async fn issue(state: &AppState, request: serde_json::Value) -> AppResult<TokenResponse> {
    Ok(Box::pin(token_inner(
        None,
        state,
        &TelemetryContext::default(),
        &HeaderMap::new(),
        serde_json::from_value(request).unwrap(),
    ))
    .await?
    .0)
}

async fn active(state: &AppState, client: &str, raw: &str) -> serde_json::Value {
    let response = Box::pin(introspect(
        State(state.clone()),
        None,
        HeaderMap::new(),
        Form(serde_json::from_value(json!({"client_id":client,"token":raw})).unwrap()),
    ))
    .await;
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap(),
    )
    .unwrap()
}

async fn choose(state: &AppState, client: &str, issuer: Option<&str>) {
    oauth_client_service::admin_update_client(
        &state.db,
        client,
        oauth_client_service::AdminUpdateClient {
            token_issuer: Some(issuer.map(str::to_owned)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn check(state: &AppState, raw: &str, expected: &str) {
    let claims = jwt::verify_token(&state.jwt_keys, &state.config, raw).unwrap();
    assert_eq!(claims.iss, expected);
    assert_eq!(claims.aud, expected);
}

#[tokio::test]
async fn two_issuers_code_id_refresh_broker_and_rollback() {
    for broker in [false, true] {
        let (mut state, client, user, scope) = fixture(broker).await;
        let mut chain = None;
        let mut binding = None;
        for (selection, address, expected) in [
            (None, None, OLD),
            (None, Some(ISSUER), ISSUER),
            (None, None, OLD),
            (Some(ISSUER), None, ISSUER),
            (Some(OLD), Some(ISSUER), OLD),
            (Some("https://retired.example"), None, OLD),
            (Some("https://retired.example"), Some(ISSUER), ISSUER),
            // No address announces this name, so no app may receive it.
            (Some(NEW), None, OLD),
        ] {
            state.config.domain_aliases.request_issuer = address.map(str::to_owned);
            if chain.is_some() {
                choose(&state, &client, selection).await;
            }
            let code = Uuid::new_v4().to_string();
            insert_authorization_code(&state.db, &code, &client, &user, &scope).await;
            let response = issue(
                &state,
                json!({"grant_type":"authorization_code","code":code,
                "client_id":client,"redirect_uri":"http://localhost/callback"}),
            )
            .await
            .unwrap();
            check(&state, &response.access_token, expected);
            let checker = Uuid::new_v4().to_string();
            insert_public_client(&state.db, &checker, "openid").await;
            let evidence = active(&state, &checker, &response.access_token).await;
            assert_eq!(evidence["iss"], expected);
            let mut policy = jsonwebtoken::Validation::new(Algorithm::RS256);
            policy.set_issuer(&[expected]);
            policy.set_audience(&[&client]);
            let id = jsonwebtoken::decode::<jwt::IdTokenClaims>(
                response.id_token.as_deref().unwrap(),
                &state.jwt_keys.decoding,
                &policy,
            )
            .unwrap();
            assert_eq!(id.claims.sub, user);
            let refresh = chain.take().or(response.refresh_token).unwrap();
            check(&state, &refresh, OLD);
            let rotated = issue(
                &state,
                json!({"grant_type":"refresh_token","refresh_token":refresh,
                "client_id":client}),
            )
            .await
            .unwrap();
            check(&state, &rotated.access_token, expected);
            chain = rotated.refresh_token;
            check(&state, chain.as_deref().unwrap(), OLD);
            if broker {
                binding = binding.or(response.binding_id);
                let result = issue(
                    &state,
                    json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange",
                    "subject_token_type":oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE,
                    "subject_token":binding,"client_id":client,"scope":"openid"}),
                )
                .await
                .unwrap();
                check(&state, &result.access_token, expected);
            }
        }
    }
}

fn resign(state: &AppState, raw: &str, name: &str) -> String {
    let mut claims = jwt::verify_token(&state.jwt_keys, &state.config, raw).unwrap();
    claims.iss = name.into();
    claims.aud = name.into();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(state.jwt_keys.kid.clone());
    encode(&header, &claims, &state.jwt_keys.encoding).unwrap()
}

#[tokio::test]
async fn two_issuers_rest_introspect_refresh_revoke_and_exchange() {
    let (state, client, user, scope) = fixture(false).await;
    let secret = crate::crypto::token::generate_random_token();
    state
        .db
        .collection::<OauthClient>(OAUTH_CLIENTS)
        .update_one(
            doc! {"_id": &client},
            doc! {"$set":{"delegation_scopes":"proxy", "client_type":"confidential",
            "client_secret_hash":crate::crypto::token::hash_token(&secret)}},
        )
        .await
        .unwrap();
    let verifier = Uuid::new_v4().to_string();
    insert_public_client(&state.db, &verifier, "openid").await;
    for (name, valid) in [
        (OLD, true),
        (ISSUER, true),
        ("https://unknown.example", false),
        (OLD, true),
    ] {
        choose(&state, &client, (name == ISSUER).then_some(ISSUER)).await;
        let code = Uuid::new_v4().to_string();
        insert_authorization_code(&state.db, &code, &client, &user, &scope).await;
        let tokens = issue(
            &state,
            json!({"grant_type":"authorization_code","code":code,
            "client_id":client,"client_secret":secret,"redirect_uri":"http://localhost/callback"}),
        )
        .await
        .unwrap();
        let access = resign(&state, &tokens.access_token, name);
        let raw = tokens.refresh_token.unwrap();
        let refresh = resign(&state, &raw, name);
        assert_eq!(sa_middleware_accepts(&state, &access).await, valid);
        assert_eq!(active(&state, &verifier, &access).await["active"], valid);
        let exchange = issue(&state, json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange",
            "subject_token_type":"urn:ietf:params:oauth:token-type:access_token","subject_token":access,
            "client_id":client,"client_secret":secret,"scope":"proxy"})).await;
        if valid {
            check(&state, &exchange.unwrap().access_token, name);
        } else {
            assert!(exchange.is_err());
        }
        let rotated = issue(
            &state,
            json!({"grant_type":"refresh_token","refresh_token":refresh,
            "client_id":client,"client_secret":secret}),
        )
        .await;
        let target = if valid {
            rotated.unwrap().refresh_token.unwrap()
        } else {
            assert!(rotated.is_err());
            raw
        };
        let evidence = active(&state, &verifier, &target).await;
        assert_eq!(evidence["active"], true);
        let body = serde_json::from_value(json!({"token":resign(&state, &target, name),
            "client_id":client,"client_secret":secret}))
        .unwrap();
        revoke(
            AuditIp(None),
            State(state.clone()),
            HeaderMap::new(),
            Form(body),
        )
        .await
        .unwrap();
        assert_eq!(active(&state, &verifier, &target).await["active"], !valid);
    }
}

async fn call(
    app: &axum::Router,
    host: (&str, Option<&str>, bool),
    path: &str,
    body: Option<(&str, String)>,
) -> serde_json::Value {
    use axum::{
        body::Body,
        http::{Request, header},
    };
    use tower::ServiceExt;
    let (host, forwarded, trusted) = host;
    let peer = if trusted {
        "127.0.0.1:5555"
    } else {
        "127.0.0.2:5555"
    };
    let mut request = Request::builder()
        .uri(path)
        .header(header::HOST, host)
        .header(header::USER_AGENT, "issuer test")
        .extension(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            peer.parse().unwrap(),
        ));
    if let Some(value) = forwarded {
        request = request.header("x-forwarded-host", value);
    }
    let request = match body {
        Some((kind, body)) => request
            .method("POST")
            .header(header::CONTENT_TYPE, kind)
            .body(Body::from(body)),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert!(
        status.is_success(),
        "{path} {status} {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

/// An app that reads discovery at an address and compares the issuer of its
/// tokens with it has to keep working, whatever is configured. Adding the
/// issuer address must not change what any other address answers.
#[tokio::test]
async fn two_issuers_every_address_issues_the_name_it_announces() {
    let (mut state, _, user, _) = fixture(false).await;
    state.config.trusted_proxy_ips = vec!["127.0.0.1".parse().unwrap()];
    let mut before = std::collections::HashMap::new();
    for configured in [false, true] {
        let aliases = &mut state.config.domain_aliases;
        aliases.base_urls = vec![OLD.into()];
        aliases.issuer_url = None;
        if configured {
            aliases.base_urls.push(ISSUER.into());
            aliases.issuer_url = Some(ISSUER.into());
        }
        let (public, _) = crate::routes::build_router_with_state(state.clone());
        let app = public.with_state(state.clone());
        for (row, (host, forwarded, trusted, resource, expected)) in [
            ("old.example", None, false, OLD, OLD),
            ("new.example", None, false, NEW, OLD),
            ("auth.example", None, false, ISSUER, ISSUER),
            ("unknown.example", None, false, NEW, OLD),
            // Only a trusted proxy may name another host.
            ("new.example", Some("auth.example"), false, NEW, OLD),
            (
                "unknown.example",
                Some("auth.example"),
                true,
                ISSUER,
                ISSUER,
            ),
            ("auth.example", Some("old.example"), true, OLD, OLD),
            (
                "auth.example",
                Some("old.example, auth.example"),
                true,
                NEW,
                OLD,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let (resource, expected) = if !configured && resource == ISSUER {
                (NEW, OLD)
            } else {
                (resource, expected)
            };
            let at = (host, forwarded, trusted);
            let base = if expected == ISSUER { ISSUER } else { NEW };
            for path in [
                "/.well-known/openid-configuration",
                "/.well-known/oauth-authorization-server",
            ] {
                let mut doc = call(&app, at, path, None).await;
                assert_eq!(doc["issuer"], expected);
                assert_eq!(
                    doc["authorization_endpoint"],
                    crate::mw::browser_cookies::authorize_url(&state.config)
                );
                for (key, suffix) in [
                    ("token_endpoint", "oauth/token"),
                    ("userinfo_endpoint", "oauth/userinfo"),
                    ("introspection_endpoint", "oauth/introspect"),
                    ("revocation_endpoint", "oauth/revoke"),
                    ("jwks_uri", ".well-known/jwks.json"),
                    ("pushed_authorization_request_endpoint", "oauth/par"),
                ] {
                    assert_eq!(doc[key], format!("{base}/{suffix}"));
                }
                let fields = doc.as_object_mut().unwrap();
                fields.remove("nyxid_api_origins");
                if expected == OLD {
                    let first = before.entry((row, path)).or_insert_with(|| doc.clone());
                    assert_eq!(&doc, first);
                }
            }
            let doc = call(&app, at, "/.well-known/oauth-protected-resource", None).await;
            assert_eq!(doc["authorization_servers"], json!([expected]));
            assert_eq!(doc["resource"], format!("{resource}/mcp"));

            let registered = call(
                &app,
                at,
                "/oauth/register",
                Some((
                    "application/json",
                    json!({"client_name":"Example",
                        "redirect_uris":["http://localhost/callback"]})
                    .to_string(),
                )),
            )
            .await;
            let client = registered["client_id"].as_str().unwrap();
            assert!(
                oauth_client_service::get_client(&state.db, client)
                    .await
                    .unwrap()
                    .token_issuer
                    .is_none()
            );
            let code = Uuid::new_v4().to_string();
            let scope = "openid offline_access";
            insert_authorization_code(&state.db, &code, client, &user, scope).await;
            let form = "application/x-www-form-urlencoded";
            let mut request = format!(
                "grant_type=authorization_code&code={code}&client_id={client}\
                 &redirect_uri=http%3A%2F%2Flocalhost%2Fcallback"
            );
            for _ in 0..2 {
                let tokens = call(&app, at, "/oauth/token", Some((form, request))).await;
                let access = tokens["access_token"].as_str().unwrap();
                check(&state, access, expected);
                if let Some(id) = tokens["id_token"].as_str() {
                    let mut policy = jsonwebtoken::Validation::new(Algorithm::RS256);
                    policy.set_issuer(&[expected]);
                    policy.set_audience(&[client]);
                    jsonwebtoken::decode::<jwt::IdTokenClaims>(
                        id,
                        &state.jwt_keys.decoding,
                        &policy,
                    )
                    .unwrap();
                }
                let token = format!("client_id={client}&token={access}");
                let read = call(&app, at, "/oauth/introspect", Some((form, token))).await;
                assert_eq!(read["active"], true);
                assert_eq!(read["iss"], expected);
                let refresh = tokens["refresh_token"].as_str().unwrap();
                request =
                    format!("grant_type=refresh_token&refresh_token={refresh}&client_id={client}");
            }
        }
    }
    let metrics = crate::services::job_health::metrics::render(&state.jobs, false);
    assert!(metrics.contains(
        r#"nyxid_oidc_discovery_requests_total{document="openid-configuration",origin="https://auth.example"} 2"#
    ));
    assert!(!metrics.contains("unknown.example"));
}

#[tokio::test]
async fn two_issuers_distinct_audience_and_legacy_row() {
    let (mut state, client, user, scope) = fixture(false).await;
    let legacy = state
        .db
        .collection::<mongodb::bson::Document>(OAUTH_CLIENTS)
        .find_one(doc! {"_id": &client})
        .await
        .unwrap()
        .unwrap();
    assert!(!legacy.contains_key("token_issuer"));
    assert!(
        mongodb::bson::from_document::<OauthClient>(legacy)
            .unwrap()
            .token_issuer
            .is_none()
    );
    state.config.domain_aliases.jwt_audience = Some("urn:api".into());
    choose(&state, &client, Some(ISSUER)).await;
    insert_authorization_code(&state.db, "aud-code", &client, &user, &scope).await;
    let result = issue(
        &state,
        json!({"grant_type":"authorization_code","code":"aud-code",
        "client_id":client,"redirect_uri":"http://localhost/callback"}),
    )
    .await
    .unwrap();
    let claims = jwt::verify_token(&state.jwt_keys, &state.config, &result.access_token).unwrap();
    assert_eq!(claims.aud, "urn:api");
    assert_eq!(claims.iss, ISSUER);
    assert_eq!(
        state.config.accepted_jwt_audiences(),
        ["urn:api", NEW, OLD, ISSUER]
    );
}

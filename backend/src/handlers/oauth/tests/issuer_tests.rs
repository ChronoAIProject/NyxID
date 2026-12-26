use super::*;
use serde_json::json;

const OLD: &str = "https://old.example";
const NEW: &str = "https://new.example";

async fn fixture(broker: bool) -> (AppState, String, String, String) {
    let db = crate::test_utils::connect_transaction_test_database("two_issuers").await;
    let mut state = test_app_state(db.clone());
    state.config.base_url = NEW.into();
    state.config.jwt_issuer = OLD.into();
    state.config.domain_aliases.base_urls = vec![OLD.into()];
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
        let (state, client, user, scope) = fixture(broker).await;
        use crate::services::feature_flag_service::{self as flags, FlagTarget};
        flags::set_platform_override(
            &state.db,
            "oauth:issuer-by-host",
            &FlagTarget::Global,
            true,
            &user,
        )
        .await
        .unwrap();
        assert!(state.issuer_by_host.enabled(&state.db).await);
        let mut chain = None;
        let mut binding = None;
        for (selection, expected) in [
            (None, OLD),
            (Some(NEW), NEW),
            (None, OLD),
            (Some("https://retired.example"), OLD),
        ] {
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
        (NEW, true),
        ("https://unknown.example", false),
        (OLD, true),
    ] {
        choose(&state, &client, (name == NEW).then_some(NEW)).await;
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

#[tokio::test]
async fn two_issuers_discovery_registration_forwarding_and_metrics() {
    use crate::services::feature_flag_service::{self as flags, FlagTarget};
    use axum::{
        body::Body,
        extract::ConnectInfo,
        http::{Request, header},
    };
    use tower::ServiceExt;
    let (mut state, _, _, _) = fixture(false).await;
    state.config.trusted_proxy_ips = vec!["127.0.0.1".parse().unwrap()];
    assert!(
        flags::set_platform_override(
            &state.db,
            "oauth:issuer-by-host",
            &FlagTarget::User(Uuid::new_v4().to_string()),
            true,
            "actor"
        )
        .await
        .is_err()
    );
    let mut baseline = std::collections::HashMap::new();
    for enabled in [false, true] {
        if enabled {
            flags::set_platform_override(
                &state.db,
                "oauth:issuer-by-host",
                &FlagTarget::Global,
                true,
                &Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
            assert!(
                !state.issuer_by_host.enabled(&state.db).await,
                "snapshot shared until expiry"
            );
            state.issuer_by_host = Default::default();
        }
        let (public, _) = crate::routes::build_router_with_state(state.clone());
        let app = public.with_state(state.clone());
        for (host, forwarded, trusted, matched) in [
            ("old.example", None, false, Some(OLD)),
            ("new.example", None, false, Some(NEW)),
            ("unknown.example", None, false, None),
            ("new.example", Some("old.example"), false, Some(NEW)),
            ("unknown.example", Some("new.example"), true, Some(NEW)),
            ("new.example", Some("old.example, new.example"), true, None),
        ] {
            let selected = matched.filter(|_| enabled);
            for path in [
                "/.well-known/openid-configuration",
                "/.well-known/oauth-authorization-server",
                "/.well-known/oauth-protected-resource",
                "/oauth/register",
            ] {
                let mut req = Request::builder()
                    .uri(path)
                    .header(header::HOST, host)
                    .header(header::USER_AGENT, "issuer test")
                    .extension(ConnectInfo::<std::net::SocketAddr>(
                        if trusted {
                            "127.0.0.1:5555"
                        } else {
                            "127.0.0.2:5555"
                        }
                        .parse()
                        .unwrap(),
                    ));
                if let Some(value) = forwarded {
                    req = req.header("x-forwarded-host", value);
                }
                let registration = path == "/oauth/register";
                let req = if registration {
                    req.method("POST").header(header::CONTENT_TYPE,"application/json")
                        .body(Body::from(r#"{"client_name":"Example","redirect_uris":["http://localhost:5123/callback"]}"#)).unwrap()
                } else {
                    req.body(Body::empty()).unwrap()
                };
                let response = app.clone().oneshot(req).await.unwrap();
                assert!(
                    response.status().is_success(),
                    "{path} {}",
                    response.status()
                );
                if !registration && selected.is_some() {
                    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
                }
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if registration {
                    let client = oauth_client_service::get_client(
                        &state.db,
                        doc["client_id"].as_str().unwrap(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(
                        client.token_issuer.as_deref(),
                        enabled
                            .then_some(matched.unwrap_or(NEW))
                            .filter(|v| *v != OLD)
                    );
                } else if path.ends_with("protected-resource") {
                    assert_eq!(
                        doc["authorization_servers"],
                        json!([selected.unwrap_or(OLD)])
                    );
                    assert_eq!(doc["resource"], format!("{}/mcp", matched.unwrap_or(NEW)));
                } else {
                    if selected.is_none() {
                        assert_eq!(
                            &bytes,
                            baseline.entry(path).or_insert_with(|| bytes.clone())
                        );
                    }
                    assert_eq!(doc["issuer"], selected.unwrap_or(OLD));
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
                        ("registration_endpoint", "oauth/register"),
                    ] {
                        if key == "registration_endpoint" && path.ends_with("openid-configuration")
                        {
                            assert!(doc.get(key).is_none());
                        } else {
                            assert_eq!(doc[key], format!("{}/{suffix}", selected.unwrap_or(NEW)));
                        }
                    }
                }
            }
        }
    }
    let metrics = crate::services::job_health::metrics::render(&state.jobs, false);
    assert!(metrics.contains(
        r#"nyxid_oidc_discovery_requests_total{document="openid-configuration",origin="other"} 4"#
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
    choose(&state, &client, Some(NEW)).await;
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
    assert_eq!(claims.iss, NEW);
    assert_eq!(state.config.accepted_jwt_audiences(), ["urn:api", NEW, OLD]);
}

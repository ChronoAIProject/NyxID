use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::AppState;
use crate::mw::cookie_domain::DiscoveryOrigin;
use crate::services::oauth_broker_service;

pub(crate) const OPENID_CONFIGURATION_SCOPES_SUPPORTED: &[&str] = &[
    "openid",
    "profile",
    "email",
    "roles",
    "groups",
    "offline_access",
    "machine",
    crate::services::oauth_client_service::ORG_MEMBERSHIPS_SCOPE,
];
pub(crate) const OAUTH_AUTHORIZATION_SERVER_SCOPES_SUPPORTED: &[&str] = &[
    "openid",
    "profile",
    "email",
    "roles",
    "groups",
    "offline_access",
    "machine",
    "proxy",
    crate::services::oauth_client_service::ORG_MEMBERSHIPS_SCOPE,
];

/// GET /.well-known/openid-configuration
///
/// OpenID Connect Discovery endpoint. Returns the provider metadata
/// so relying parties can auto-configure themselves.
pub async fn openid_configuration(
    State(state): State<AppState>,
    origin: Option<Extension<DiscoveryOrigin>>,
) -> Json<serde_json::Value> {
    let origin = origin.as_ref().map(|Extension(origin)| origin.0.as_str());
    let base = origin
        .map(|s| s.trim_end_matches('/'))
        .unwrap_or(&state.config.base_url);

    Json(serde_json::json!({
        "issuer": origin.unwrap_or(&state.config.jwt_issuer),
        "nyxid_api_origins": state.config.accepted_base_urls().collect::<Vec<_>>(),
        "authorization_endpoint": crate::mw::browser_cookies::authorize_url(&state.config),
        "token_endpoint": format!("{base}/oauth/token"),
        "pushed_authorization_request_endpoint": format!("{base}/oauth/par"),
        "require_pushed_authorization_requests": false,
        "request_uri_parameter_supported": true,
        "userinfo_endpoint": format!("{base}/oauth/userinfo"),
        "jwks_uri": format!("{base}/.well-known/jwks.json"),
        "response_types_supported": ["code"],
        "grant_types_supported": [
            "authorization_code",
            "refresh_token",
            "client_credentials",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        ],
        "subject_token_types_supported": [
            "urn:ietf:params:oauth:token-type:access_token",
            oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE,
        ],
        "nyxid_broker_binding_supported": true,
        "oauth_broker_binding_revocation_webhook_supported": true,
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "dpop_signing_alg_values_supported": ["ES256"],
        "tls_client_certificate_bound_access_tokens": true,
        "introspection_endpoint": format!("{base}/oauth/introspect"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "scopes_supported": OPENID_CONFIGURATION_SCOPES_SUPPORTED,
        "claims_supported": ["sub", "iss", "aud", "exp", "iat", "email", "email_verified", "name", "picture", "nonce", "at_hash", "roles", "groups", "permissions", "acr", "amr", "auth_time", "sid"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
        "userinfo_signing_alg_values_supported": ["none"],
    }))
}

/// GET /.well-known/oauth-authorization-server
///
/// RFC 8414 OAuth Authorization Server Metadata. MCP clients check this
/// endpoint before falling back to `/.well-known/openid-configuration`.
pub async fn oauth_authorization_server_metadata(
    State(state): State<AppState>,
    origin: Option<Extension<DiscoveryOrigin>>,
) -> Json<serde_json::Value> {
    let origin = origin.as_ref().map(|Extension(origin)| origin.0.as_str());
    let base = origin
        .map(|s| s.trim_end_matches('/'))
        .unwrap_or(&state.config.base_url);

    Json(serde_json::json!({
        "issuer": origin.unwrap_or(&state.config.jwt_issuer),
        "authorization_endpoint": crate::mw::browser_cookies::authorize_url(&state.config),
        "token_endpoint": format!("{base}/oauth/token"),
        "pushed_authorization_request_endpoint": format!("{base}/oauth/par"),
        "require_pushed_authorization_requests": false,
        "request_uri_parameter_supported": true,
        "registration_endpoint": format!("{base}/oauth/register"),
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
        "userinfo_endpoint": format!("{base}/oauth/userinfo"),
        "jwks_uri": format!("{base}/.well-known/jwks.json"),
        "introspection_endpoint": format!("{base}/oauth/introspect"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "scopes_supported": OAUTH_AUTHORIZATION_SERVER_SCOPES_SUPPORTED,
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": [
            "authorization_code",
            "refresh_token",
            "client_credentials",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        ],
        "subject_token_types_supported": [
            "urn:ietf:params:oauth:token-type:access_token",
            oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE,
        ],
        "nyxid_broker_binding_supported": true,
        "oauth_broker_binding_revocation_webhook_supported": true,
        "code_challenge_methods_supported": ["S256"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "dpop_signing_alg_values_supported": ["ES256"],
        "tls_client_certificate_bound_access_tokens": true,
        "claims_supported": ["sub", "iss", "aud", "exp", "iat", "email", "email_verified", "name", "picture", "nonce", "at_hash", "roles", "groups", "permissions", "acr", "amr", "auth_time", "sid"],
    }))
}

/// GET /.well-known/oauth-protected-resource
///
/// RFC 9728 Protected Resource Metadata. MCP clients use this to discover
/// where to authenticate (NyxID's OAuth endpoints) before connecting.
pub async fn oauth_protected_resource(
    State(state): State<AppState>,
    request_origin: Option<Extension<crate::mw::cookie_domain::McpResourceOrigin>>,
    origin: Option<Extension<DiscoveryOrigin>>,
) -> Json<serde_json::Value> {
    let base = &state.config.base_url;
    // RFC 9728 §3.3: `resource` must be the identifier the client used. A
    // client still configured with an API alias keeps that origin's `/mcp`;
    // every other request keeps the canonical base.
    let resource_base = request_origin
        .as_ref()
        .map_or(base.as_str(), |Extension(origin)| origin.0.as_str());
    // An issuer pinned to a configured API alias must still be the discovery
    // identity (RFC 8414), whichever API origin names the resource.
    // Preserve the existing base for unrelated/custom issuers and unset aliases.
    let pinned = state
        .config
        .accepted_base_urls()
        .find(|origin| *origin == state.config.jwt_issuer)
        .unwrap_or(base);
    let authorization_server = origin
        .as_ref()
        .map_or(pinned, |Extension(origin)| &origin.0);

    Json(serde_json::json!({
        "resource": format!("{}/mcp", resource_base.trim_end_matches('/')),
        "authorization_servers": [authorization_server],
        // Aligned with DEFAULT_MCP_ALLOWED_SCOPES (NyxID#1222/#1226): clients
        // use this list to decide which scopes to request.
        "scopes_supported": ["openid", "profile", "email", "roles", "groups", "proxy", "machine", "offline_access"],
        "bearer_methods_supported": ["header"],
    }))
}

/// GET /.well-known/jwks.json
///
/// JSON Web Key Set endpoint. Returns the public key(s) used to sign JWTs
/// so relying parties can verify token signatures.
pub async fn jwks(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "keys": state.jwt_keys.public_keys(&state.jwk_json)
    }))
}

/// GET /.well-known/openai-apps-challenge
///
/// OpenAI plugin-portal domain verification for the MCP host. Returns the
/// configured token as bare plain text, or 404 when none is configured.
pub async fn openai_apps_challenge(State(state): State<AppState>) -> Response {
    match &state.config.openai_apps_challenge_token {
        Some(token) => (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            token.clone(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn native_app_link_paths() -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct ClaimedPaths {
        paths: Vec<String>,
    }
    serde_json::from_str::<ClaimedPaths>(include_str!("../../../shared/native-app-links.json"))
        .expect("checked native app link manifest")
        .paths
}

/// Public Digital Asset Links. Identity is deployment configuration; serving
/// hosts use the same app and the mobile build attaches the shared path list.
pub async fn android_asset_links(State(state): State<AppState>) -> Response {
    let Some(package) = state.config.android_app_package.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state.config.android_app_sha256_cert_fingerprints.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        axum::Extension(crate::mw::security_headers::SharedCacheAllowed),
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        Json(serde_json::json!([{
            "relation": ["delegate_permission/common.handle_all_urls"],
            "target": { "namespace": "android_app", "package_name": package,
                "sha256_cert_fingerprints": state.config.android_app_sha256_cert_fingerprints }
        }])),
    )
        .into_response()
}

/// GET /.well-known/apple-app-site-association
///
/// Apple fetches this file without authentication. Keep the response
/// independent of the request host so both API origins in a migration overlap
/// advertise the same released mobile application. The app identity comes
/// from the existing APNs configuration; without it, claiming links would be
/// worse than returning a cacheable 404.
pub async fn apple_app_site_association(State(state): State<AppState>) -> Response {
    let Some(app_id) = crate::config::mobile_app_links::apple_app_id(&state.config) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let body = serde_json::json!({
        "applinks": {
            "details": [{
                "appID": app_id,
                "paths": native_app_link_paths()
            }]
        }
    });

    (
        axum::Extension(crate::mw::security_headers::SharedCacheAllowed),
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        Json(body),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        OAUTH_AUTHORIZATION_SERVER_SCOPES_SUPPORTED, OPENID_CONFIGURATION_SCOPES_SUPPORTED,
        apple_app_site_association, oauth_authorization_server_metadata, oauth_protected_resource,
        openai_apps_challenge, openid_configuration,
    };
    use crate::services::oauth_broker_service::{BROKER_BINDING_SCOPE, BROKER_SUBJECT_TOKEN_TYPE};
    use axum::{extract::State, http::header};

    #[tokio::test]
    async fn jwks_http_handler_publishes_active_and_retained_spki_keys_then_retires() {
        use tower::ServiceExt;
        let (old, current) = crate::crypto::jwt::test_rotation_keys();
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.jwt_keys = current;
        // A stale legacy snapshot must not replace the validated active JWK.
        state.jwk_json = serde_json::json!({"kid":"stale-legacy-snapshot"});
        async fn fetch(state: crate::AppState) -> serde_json::Value {
            let response = axum::Router::new()
                .route("/.well-known/jwks.json", axum::routing::get(super::jwks))
                .with_state(state)
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/.well-known/jwks.json")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 16_384)
                .await
                .unwrap();
            serde_json::from_slice(&body).unwrap()
        }
        let overlap = fetch(state.clone()).await;
        let keys = overlap["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        for signer in [&old, &state.jwt_keys] {
            let jwk = keys.iter().find(|key| key["kid"] == signer.kid).unwrap();
            assert_eq!(jwk["kty"], "RSA");
            assert_eq!(jwk["alg"], "RS256");
            assert!(jwk.get("d").is_none());
            assert!(jwk["n"].as_str().unwrap().len() >= 512);
            let token = crate::crypto::jwt::generate_access_token(
                signer,
                &state.config,
                &uuid::Uuid::new_v4(),
                "openid",
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let decoding =
                jsonwebtoken::DecodingKey::from_jwk(&serde_json::from_value(jwk.clone()).unwrap())
                    .unwrap();
            let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
            validation.set_issuer(&[&state.config.jwt_issuer]);
            validation.set_audience(&[&state.config.base_url]);
            jsonwebtoken::decode::<crate::crypto::jwt::Claims>(&token, &decoding, &validation)
                .unwrap();
        }
        state.jwt_keys.retained.clear();
        let retired = fetch(state.clone()).await;
        assert_eq!(retired["keys"].as_array().unwrap().len(), 1);
        assert_eq!(retired["keys"][0]["kid"], state.jwt_keys.kid);
    }

    #[test]
    fn public_discovery_scopes_do_not_include_broker_binding_scope() {
        assert!(!OPENID_CONFIGURATION_SCOPES_SUPPORTED.contains(&BROKER_BINDING_SCOPE));
        assert!(!OAUTH_AUTHORIZATION_SERVER_SCOPES_SUPPORTED.contains(&BROKER_BINDING_SCOPE));
    }

    #[tokio::test]
    async fn openai_apps_challenge_serves_configured_token_as_plain_text() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.openai_apps_challenge_token = Some("challenge-token-123".to_string());

        let response = openai_apps_challenge(State(state)).await;

        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            response.headers()[axum::http::header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(&body[..], b"challenge-token-123");
    }

    #[tokio::test]
    async fn openai_apps_challenge_is_not_found_when_unconfigured() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.openai_apps_challenge_token = None;

        let response = openai_apps_challenge(State(state)).await;

        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn apple_app_site_association_uses_apns_identity_and_is_host_independent() {
        use axum::{Router, body::Body, http::Request, routing::get};
        use tower::ServiceExt;

        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.apns_team_id = Some("TEAM123".into());
        state.config.apns_topic = Some("fun.chrono-ai.nyxid".into());
        let app = Router::new()
            .route(
                "/.well-known/apple-app-site-association",
                get(apple_app_site_association),
            )
            .with_state(state);

        let mut bodies = Vec::new();
        for host in ["api.nyxid.ai", "nyx-api.chrono-ai.fun"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/.well-known/apple-app-site-association")
                        .header("host", host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "public, max-age=300"
            );
            bodies.push(
                axum::body::to_bytes(response.into_body(), 16_384)
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(bodies[0], bodies[1]);
        let value: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
        assert_eq!(
            value["applinks"]["details"][0]["appID"],
            "TEAM123.fun.chrono-ai.nyxid"
        );
        assert!(
            value["applinks"]["details"][0]["paths"]
                .as_array()
                .unwrap()
                .iter()
                .any(|path| path == "/login/device")
        );
    }

    #[tokio::test]
    async fn apple_app_site_association_is_not_found_without_apns_identity() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        for (team, bundle) in [
            (None, None),
            (Some("TEAM123"), Some(" ")),
            (Some("\t"), Some("com.example.nyxid")),
        ] {
            state.config.apns_team_id = team.map(str::to_owned);
            state.config.apns_topic = bundle.map(str::to_owned);
            let response = apple_app_site_association(State(state.clone())).await;
            assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn protected_resource_metadata_advertises_mcp_default_scopes() {
        // NyxID#1226: clients pick their requested scopes from this list, so
        // it must cover everything a defaulted MCP DCR client is granted.
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://id.example.test".to_string();

        let axum::Json(value) = oauth_protected_resource(State(state), None, None).await;
        assert_eq!(value["resource"], "https://id.example.test/mcp");
        let scopes: Vec<&str> = value["scopes_supported"]
            .as_array()
            .expect("scopes_supported array")
            .iter()
            .filter_map(|scope| scope.as_str())
            .collect();
        for scope in
            crate::services::oauth_client_service::DEFAULT_MCP_ALLOWED_SCOPES.split_whitespace()
        {
            assert!(
                scopes.contains(&scope),
                "protected-resource metadata missing MCP default scope: {scope}"
            );
        }
    }

    #[tokio::test]
    async fn domain_alias_discovery_keeps_pinned_issuer_and_advertises_api_origins() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://new.example".into();
        state.config.jwt_issuer = "https://old.example".into();
        state.config.domain_aliases.base_urls = vec!["https://old.example".into()];
        state.config.domain_aliases.frontend_urls = vec!["https://old-app.example".into()];
        let axum::Json(value) = openid_configuration(State(state.clone()), None).await;
        assert_eq!(value["issuer"], "https://old.example");
        assert_eq!(value["token_endpoint"], "https://new.example/oauth/token");
        assert_eq!(
            value["nyxid_api_origins"],
            serde_json::json!(["https://new.example", "https://old.example"])
        );
        let axum::Json(resource) = oauth_protected_resource(State(state.clone()), None, None).await;
        assert_eq!(resource["resource"], "https://new.example/mcp");
        assert_eq!(
            resource["authorization_servers"],
            serde_json::json!(["https://old.example"])
        );
        state.config.domain_aliases.base_urls.clear();
        let axum::Json(resource) = oauth_protected_resource(State(state), None, None).await;
        assert_eq!(
            resource["authorization_servers"],
            serde_json::json!(["https://new.example"])
        );
    }

    #[tokio::test]
    async fn openid_configuration_returns_expected_metadata() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://id.example.test".to_string();
        state.config.frontend_url = "https://web.example.test".to_string();
        state.config.jwt_issuer = "nyxid-test".to_string();

        let axum::Json(value) = openid_configuration(State(state), None).await;

        assert_eq!(value["issuer"], "nyxid-test");
        assert_eq!(
            value["authorization_endpoint"],
            "https://web.example.test/oauth/authorize"
        );
        assert_eq!(
            value["token_endpoint"],
            "https://id.example.test/oauth/token"
        );
        assert_eq!(
            value["pushed_authorization_request_endpoint"],
            "https://id.example.test/oauth/par"
        );
        assert_eq!(value["require_pushed_authorization_requests"], false);
        assert_eq!(value["request_uri_parameter_supported"], true);
        assert_eq!(
            value["userinfo_endpoint"],
            "https://id.example.test/oauth/userinfo"
        );
        assert_eq!(
            value["jwks_uri"],
            "https://id.example.test/.well-known/jwks.json"
        );
        assert_eq!(
            value["grant_types_supported"],
            serde_json::json!([
                "authorization_code",
                "refresh_token",
                "client_credentials",
                "urn:ietf:params:oauth:grant-type:token-exchange"
            ])
        );
        assert_eq!(
            value["subject_token_types_supported"],
            serde_json::json!([
                "urn:ietf:params:oauth:token-type:access_token",
                BROKER_SUBJECT_TOKEN_TYPE
            ])
        );
        assert_eq!(value["nyxid_broker_binding_supported"], true);
        assert_eq!(
            value["oauth_broker_binding_revocation_webhook_supported"],
            true
        );
        assert_eq!(
            value["scopes_supported"],
            serde_json::json!(OPENID_CONFIGURATION_SCOPES_SUPPORTED)
        );
        assert_eq!(
            value["token_endpoint_auth_methods_supported"],
            serde_json::json!(["client_secret_basic", "client_secret_post", "none"])
        );
        assert_eq!(
            value["code_challenge_methods_supported"],
            serde_json::json!(["S256"])
        );
        assert_eq!(
            value["dpop_signing_alg_values_supported"],
            serde_json::json!(["ES256"])
        );
        assert_eq!(value["tls_client_certificate_bound_access_tokens"], true);
    }

    #[tokio::test]
    async fn oauth_authorization_server_metadata_returns_expected_metadata() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://authz.example.test".to_string();
        state.config.jwt_issuer = "authz-issuer".to_string();

        let axum::Json(value) = oauth_authorization_server_metadata(State(state), None).await;

        assert_eq!(value["issuer"], "authz-issuer");
        assert_eq!(
            value["registration_endpoint"],
            "https://authz.example.test/oauth/register"
        );
        assert_eq!(
            value["introspection_endpoint"],
            "https://authz.example.test/oauth/introspect"
        );
        assert_eq!(
            value["revocation_endpoint"],
            "https://authz.example.test/oauth/revoke"
        );
        assert_eq!(
            value["scopes_supported"],
            serde_json::json!(OAUTH_AUTHORIZATION_SERVER_SCOPES_SUPPORTED)
        );
        assert_eq!(
            value["response_types_supported"],
            serde_json::json!(["code"])
        );
        assert_eq!(
            value["response_modes_supported"],
            serde_json::json!(["query"])
        );
        assert_eq!(
            value["subject_token_types_supported"],
            serde_json::json!([
                "urn:ietf:params:oauth:token-type:access_token",
                BROKER_SUBJECT_TOKEN_TYPE
            ])
        );
        assert_eq!(value["nyxid_broker_binding_supported"], true);
        assert_eq!(
            value["oauth_broker_binding_revocation_webhook_supported"],
            true
        );
    }

    #[tokio::test]
    async fn oauth_protected_resource_returns_expected_metadata() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://api.example.test".to_string();

        let axum::Json(value) = oauth_protected_resource(State(state), None, None).await;

        assert_eq!(value["resource"], "https://api.example.test/mcp");
        assert_eq!(
            value["authorization_servers"],
            serde_json::json!(["https://api.example.test"])
        );
        assert_eq!(
            value["scopes_supported"],
            serde_json::json!([
                "openid",
                "profile",
                "email",
                "roles",
                "groups",
                "proxy",
                "machine",
                "offline_access"
            ])
        );
        assert_eq!(
            value["bearer_methods_supported"],
            serde_json::json!(["header"])
        );
    }
    #[tokio::test]
    async fn android_assetlinks_identity_cache_and_unconfigured() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        assert_eq!(
            super::android_asset_links(State(state.clone()))
                .await
                .status(),
            axum::http::StatusCode::NOT_FOUND
        );
        state.config.android_app_package = Some("fun.chronoai.nyxid".into());
        assert_eq!(
            super::android_asset_links(State(state.clone()))
                .await
                .status(),
            axum::http::StatusCode::NOT_FOUND
        );
        state.config.android_app_sha256_cert_fingerprints =
            vec![["AB"; 32].join(":"), ["CD"; 32].join(":")];
        let response = super::android_asset_links(State(state)).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=300"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value[0]["relation"],
            serde_json::json!(["delegate_permission/common.handle_all_urls"])
        );
        assert_eq!(value[0]["target"]["namespace"], "android_app");
        assert_eq!(value[0]["target"]["package_name"], "fun.chronoai.nyxid");
        assert_eq!(
            value[0]["target"]["sha256_cert_fingerprints"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

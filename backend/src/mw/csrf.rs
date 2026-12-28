use std::collections::BTreeSet;

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Request, header},
    middleware::Next,
    response::Response,
};
use url::Url;

use crate::errors::AppError;
use crate::mw::auth::{ACCESS_TOKEN_COOKIE_NAME, AccessScheme, AuthMethod, SESSION_COOKIE_NAME};
use crate::mw::browser_cookies::SESSION_COOKIE as ISOLATED_SESSION_COOKIE;
use crate::{AppState, config::AppConfig};

fn is_unsafe_method(method: &Method) -> bool {
    !matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

fn is_provider_callback_path(path: &str) -> bool {
    path == "/api/v1/providers/callback"
        || (path.starts_with("/api/v1/auth/social/") && path.ends_with("/callback"))
}

fn looks_like_browser_request(headers: &HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::REFERER)
        || headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-mode")
        || headers.contains_key("sec-fetch-dest")
}

fn has_browser_auth_cookie(headers: &HeaderMap, isolated: bool) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .any(|pair| {
            let Some((key, _value)) = pair.trim().split_once('=') else {
                return false;
            };
            let key = key.trim();
            if isolated {
                matches!(key, ISOLATED_SESSION_COOKIE | "__Host-nyx_mfa_challenge")
                    || key.starts_with("__Host-nyx_approval_")
            } else {
                matches!(key, SESSION_COOKIE_NAME | ACCESS_TOKEN_COOKIE_NAME)
            }
        })
}

fn extract_request_origin(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_origin)
        .or_else(|| {
            headers
                .get(header::REFERER)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_origin)
        })
}

fn parse_origin(value: &str) -> Option<String> {
    Url::parse(value)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

fn allowed_origins(
    frontend_url: &str,
    base_url: &str,
    extra_origins: &[String],
) -> BTreeSet<String> {
    [frontend_url, base_url]
        .into_iter()
        .chain(extra_origins.iter().map(String::as_str))
        .filter_map(parse_origin)
        .collect()
}

fn trusted_browser_origins(config: &AppConfig) -> BTreeSet<String> {
    if config.browser_sso.isolated_cookies {
        return parse_origin(&config.frontend_url).into_iter().collect();
    }
    let mut allowed = allowed_origins(
        &config.frontend_url,
        &config.base_url,
        &config.csrf_trusted_origins,
    );
    allowed.extend(
        config
            .domain_aliases
            .frontend_urls
            .iter()
            .chain(&config.domain_aliases.base_urls)
            .cloned(),
    );
    allowed
}

pub(crate) fn check_proxy_navigation(
    config: &AppConfig,
    auth_method: &AuthMethod,
    request: &Request<Body>,
) -> Result<(), AppError> {
    if *auth_method != AuthMethod::Session
        || !matches!(*request.method(), Method::GET | Method::HEAD)
    {
        return Ok(());
    }

    let headers = request.headers();
    let trusted = if headers.contains_key(header::ORIGIN) || headers.contains_key(header::REFERER) {
        // An explicitly configured frontend can be on a different site from the API.
        let allowed = trusted_browser_origins(config);
        [header::ORIGIN, header::REFERER].iter().all(|name| {
            headers.get_all(name).iter().all(|value| {
                let Ok(url) = Url::parse(value.to_str().unwrap_or_default()) else {
                    return false;
                };
                matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
                    && (*name != header::ORIGIN
                        || (url.path() == "/" && url.query().is_none() && url.fragment().is_none()))
                    && allowed.contains(&url.origin().ascii_serialization())
            })
        })
    } else {
        (!config.browser_sso.isolated_cookies || headers.contains_key("sec-fetch-site"))
            && headers.get_all("sec-fetch-site").iter().all(|value| {
                matches!(value.as_bytes(), b"none" | b"same-origin")
                    || (!config.browser_sso.isolated_cookies && value == "same-site")
            })
    };
    if trusted {
        Ok(())
    } else {
        Err(AppError::Forbidden("Cross-site request blocked".into()))
    }
}

// With Referrer-Policy: no-referrer, browsers can submit Origin: null
// even for the SPA's same-origin confirmation form. Require all three
// browser-controlled navigation headers and an exact continuation path.
fn same_origin_form(request: &Request<Body>, isolated: bool, namespaced: bool) -> bool {
    let path = request.uri().path();
    let consent = isolated
        && matches!(
            path,
            "/oauth/authorize/decision" | "/oauth/authorize/incremental/decision"
        );
    let confirmation = path
        .strip_prefix("/api/v1/providers/callback/continuation/")
        .and_then(|tail| tail.strip_suffix("/confirm"))
        .is_some_and(|id| {
            if namespaced {
                id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
            } else {
                isolated
            }
        });
    let headers = request.headers();
    request.method() == Method::POST
        && (confirmation || consent)
        && (!namespaced
            || (!headers.contains_key(header::REFERER)
                && headers.get_all(header::ORIGIN).iter().all(|v| v == "null")))
        && [
            ("sec-fetch-site", "same-origin"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
        ]
        .into_iter()
        .all(|(key, expected)| {
            let mut values = headers.get_all(key).iter();
            values.next().is_some_and(|v| v == expected) && (!namespaced || values.next().is_none())
        })
}

pub async fn browser_csrf_middleware(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Result<Response, AppError> {
    let upgrade = request.headers().contains_key(header::UPGRADE);
    if (!is_unsafe_method(request.method()) && !upgrade)
        || (!upgrade && is_provider_callback_path(request.uri().path()))
    {
        return Ok(next.run(request).await);
    }

    // CSRF only protects cookie-based authentication. Bearer tokens and API
    // keys are not ambient credentials — the browser never auto-attaches them,
    // so cross-origin requests that rely solely on explicit Authorization
    // headers carry no CSRF risk. This allows third-party SPAs (e.g. OAuth
    // clients on different domains) to call the proxy with Bearer tokens.
    if !has_browser_auth_cookie(request.headers(), state.config.browser_sso.isolated_cookies) {
        return Ok(next.run(request).await);
    }

    if upgrade {
        // AuthUser resolves recognized Authorization schemes before cookies,
        // and rejects invalid tokens without falling back to the cookie jar.
        // Native WebSocket clients can carry incidental shared-storage cookies.
        if request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(AccessScheme::parse)
            .is_some_and(|(_, token)| !token.is_empty())
        {
            return Ok(next.run(request).await);
        }
        let mut origins = request.headers().get_all(header::ORIGIN).iter();
        let allowed = trusted_browser_origins(&state.config);
        if !origins
            .next()
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| allowed.contains(origin))
            || origins.next().is_some()
        {
            return Err(AppError::Forbidden("Cross-site request blocked".into()));
        }
    }

    if !state.config.browser_sso.isolated_cookies && !looks_like_browser_request(request.headers())
    {
        return Ok(next.run(request).await);
    }

    let Some(request_origin) = extract_request_origin(request.headers()) else {
        let sso = &state.config.browser_sso;
        if same_origin_form(
            &request,
            sso.isolated_cookies,
            sso.cookie_namespace.is_some(),
        ) {
            return Ok(next.run(request).await);
        }
        tracing::warn!(
            path = %crate::mw::request_trace::route_label(request.extensions()),
            "Blocked unsafe browser request without Origin or Referer"
        );
        return Err(AppError::Forbidden(
            "Cross-site request blocked".to_string(),
        ));
    };

    if state.config.browser_sso.isolated_cookies {
        if Url::parse(&state.config.frontend_url)
            .is_ok_and(|url| url.origin().ascii_serialization() == request_origin)
        {
            return Ok(next.run(request).await);
        }
        return Err(AppError::Forbidden("Cross-site request blocked".into()));
    }

    let allowed = trusted_browser_origins(&state.config);
    if allowed.contains(&request_origin) {
        return Ok(next.run(request).await);
    }

    tracing::warn!(
        path = %crate::mw::request_trace::route_label(request.extensions()),
        origin = %request_origin,
        allowed_origins = ?allowed,
        "Blocked unsafe browser request with disallowed origin"
    );

    Err(AppError::Forbidden(
        "Cross-site request blocked".to_string(),
    ))
}

/// Session-authenticated upgrades also enforce Origin at the handler boundary.
pub(crate) fn check_websocket_origin(
    config: &AppConfig,
    auth_method: &AuthMethod,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    if *auth_method != AuthMethod::Session {
        return Ok(());
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if origins
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| config.frontend_origin_allowed(origin))
        && origins.next().is_none()
    {
        Ok(())
    } else {
        Err(AppError::Forbidden("Cross-site request blocked".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn explicit_authorization_upgrades_ignore_incidental_cookies_in_both_modes() {
        use axum::{Router, http::StatusCode, middleware, routing::get};
        use tower::ServiceExt;

        for isolated in [false, true] {
            let mut state = crate::test_utils::test_app_state_no_db().await;
            state.config.browser_sso.isolated_cookies = isolated;
            state.config.frontend_url = "https://browser.example.test".into();
            let app = Router::new()
                .route("/ws", get(|| async { StatusCode::NO_CONTENT }))
                .layer(middleware::from_fn_with_state(
                    state,
                    browser_csrf_middleware,
                ));
            let cookie = if isolated {
                "__Host-nyx_session=incidental-cookie"
            } else {
                "nyx_session=incidental-cookie"
            };
            for origin in [
                None,
                Some("https://tenant.example.test"),
                Some("https://browser.example.test"),
            ] {
                for authorization in [
                    None,
                    Some("Bearer native-token"),
                    Some("DPoP native-token"),
                    Some("Basic ignored"),
                    Some("Bearer "),
                ] {
                    let mut request = Request::builder()
                        .uri("/ws")
                        .header(header::UPGRADE, "websocket")
                        .header(header::COOKIE, cookie)
                        // X-API-Key follows cookies in AuthUser and must not
                        // disable cookie-origin protection on its own.
                        .header("x-api-key", "explicit-key");
                    if let Some(origin) = origin {
                        request = request.header(header::ORIGIN, origin);
                    }
                    if let Some(authorization) = authorization {
                        request = request.header(header::AUTHORIZATION, authorization);
                    }
                    let response = app
                        .clone()
                        .oneshot(request.body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    let explicit = matches!(
                        authorization,
                        Some("Bearer native-token" | "DPoP native-token")
                    );
                    assert_eq!(
                        response.status(),
                        if explicit || origin == Some("https://browser.example.test") {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::FORBIDDEN
                        },
                        "isolated={isolated}, origin={origin:?}, authorization={authorization:?}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn authorization_upgrade_never_falls_back_to_incidental_session_cookie() {
        use axum::{Router, http::StatusCode, middleware, routing::get};
        use mongodb::bson::doc;
        use tower::ServiceExt;

        let db =
            crate::test_utils::connect_transaction_test_database("csrf_native_cookie_jar").await;
        let user = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &user,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        for isolated in [false, true] {
            let mut state = crate::test_utils::test_app_state(db.clone());
            state.config.browser_sso.isolated_cookies = isolated;
            state.config.frontend_url = "https://browser.example.test".into();
            let tokens = crate::services::token_service::create_session_and_issue_tokens(
                &db,
                &state.config,
                &state.jwt_keys,
                &user,
                None,
                None,
            )
            .await
            .unwrap();
            let cookie_token = crate::crypto::token::generate_random_token();
            db.collection::<mongodb::bson::Document>(crate::models::session::COLLECTION_NAME)
                .update_one(doc! {"_id": &tokens.session_id}, doc! {"$set": {
                    "token_hash": crate::services::token_service::browser_session_hash(&cookie_token, isolated)
                }}).await.unwrap();
            let cookie = format!(
                "{}={cookie_token}",
                if isolated {
                    ISOLATED_SESSION_COOKIE
                } else {
                    SESSION_COOKIE_NAME
                }
            );
            let bearer = format!("Bearer {}", tokens.access_token);
            let app = Router::new()
                .route(
                    "/ws",
                    get(|auth: crate::mw::auth::AuthUser| async move {
                        if auth.auth_method == AuthMethod::AccessToken {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::OK
                        }
                    }),
                )
                .with_state(state.clone())
                .layer(middleware::from_fn_with_state(
                    state,
                    browser_csrf_middleware,
                ));
            for trusted_origin in [false, true] {
                for authorization in [
                    None,
                    Some(bearer.as_str()),
                    Some("Bearer invalid-token"),
                    Some("Basic ignored"),
                ] {
                    let mut request = Request::builder()
                        .uri("/ws")
                        .header(header::UPGRADE, "websocket")
                        .header(header::COOKIE, &cookie);
                    if trusted_origin {
                        request = request.header(header::ORIGIN, "https://browser.example.test");
                    }
                    if let Some(authorization) = authorization {
                        request = request.header(header::AUTHORIZATION, authorization);
                    }
                    let response = app
                        .clone()
                        .oneshot(request.body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    let expected = match authorization {
                        Some("Bearer invalid-token") => StatusCode::UNAUTHORIZED,
                        Some(value) if value == bearer => StatusCode::NO_CONTENT,
                        _ if trusted_origin => StatusCode::OK,
                        _ => StatusCode::FORBIDDEN,
                    };
                    assert_eq!(
                        response.status(),
                        expected,
                        "isolated={isolated}, trusted_origin={trusted_origin}"
                    );
                }
            }
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn no_referrer_form_requires_the_exact_same_origin_navigation() {
        let path =
            "/api/v1/providers/callback/continuation/8e1fcf2a-e679-4da2-9f54-2d90cd5f0085/confirm";
        let request = |path: &str| {
            Request::post(path)
                .header(header::ORIGIN, "null")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "navigate")
                .header("sec-fetch-dest", "document")
                .body(Body::empty())
                .unwrap()
        };
        assert!(!same_origin_form(&request(path), false, false));
        assert!(same_origin_form(&request(path), true, false));
        for isolated in [false, true] {
            assert!(same_origin_form(&request(path), isolated, true));
            assert_eq!(
                same_origin_form(&request("/oauth/authorize/decision"), isolated, true),
                isolated
            );
            for other in [
                "/api/v1/auth/logout",
                "/api/v1/providers/callback/continuation/id/confirm",
                "/api/v1/providers/callback/continuation/8e1fcf2a-e679-4da2-9f54-2d90cd5f0085/extra/confirm",
            ] {
                assert!(!same_origin_form(&request(other), isolated, true));
            }
            for (name, value) in [
                ("sec-fetch-site", "same-site"),
                ("sec-fetch-mode", "cors"),
                ("sec-fetch-dest", "iframe"),
            ] {
                let mut req = request(path);
                req.headers_mut().remove(name);
                assert!(!same_origin_form(&req, isolated, true));
                req.headers_mut().insert(name, value.parse().unwrap());
                assert!(!same_origin_form(&req, isolated, true));
            }
        }
    }

    #[tokio::test]
    async fn isolated_upgrades_and_continuation_forms_enforce_exact_browser_origin() {
        use tower::ServiceExt;
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.browser_sso.isolated_cookies = true;
        state.config.frontend_url = "https://nyxid.example".into();
        state.config.csrf_trusted_origins = vec!["https://tenant.nyxid.example".into()];
        let path =
            "/api/v1/providers/callback/continuation/8e1fcf2a-e679-4da2-9f54-2d90cd5f0085/confirm";
        let app = axum::Router::new()
            .route("/ws", axum::routing::get(|| async {}))
            .route(path, axum::routing::post(|| async {}))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                browser_csrf_middleware,
            ));
        for origin in [
            None,
            Some("https://tenant.nyxid.example"),
            Some("https://nyxid.example"),
        ] {
            let mut request = Request::builder()
                .uri("/ws")
                .header(header::UPGRADE, "websocket")
                .header(header::COOKIE, "__Host-nyx_session=proof");
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status().is_success(),
                origin == Some("https://nyxid.example")
            );
        }
        for site in ["same-origin", "same-site", "cross-site"] {
            let request = Request::builder()
                .method("POST")
                .uri(path)
                .header(header::COOKIE, "__Host-nyx_session=proof")
                .header(header::ORIGIN, "null")
                .header("sec-fetch-site", site)
                .header("sec-fetch-mode", "navigate")
                .header("sec-fetch-dest", "document")
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                app.clone()
                    .oneshot(request)
                    .await
                    .unwrap()
                    .status()
                    .is_success(),
                site == "same-origin"
            );
        }
        for origin in [
            None,
            Some("https://tenant.nyxid.example"),
            Some("https://nyxid.example"),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(origin) = origin {
                headers.insert(header::ORIGIN, origin.parse().unwrap());
            }
            assert_eq!(
                check_websocket_origin(&state.config, &AuthMethod::Session, &headers).is_ok(),
                origin == Some("https://nyxid.example")
            );
            assert!(check_websocket_origin(&state.config, &AuthMethod::ApiKey, &headers).is_ok());
        }
        for (name, value) in [
            ("origin", "https://tenant.nyxid.example"),
            ("referer", "https://tenant.nyxid.example/home"),
            ("sec-fetch-site", "same-site"),
        ] {
            let request = Request::builder()
                .header(name, value)
                .body(Body::empty())
                .unwrap();
            assert!(check_proxy_navigation(&state.config, &AuthMethod::Session, &request).is_err());
        }
        let request = Request::new(Body::empty());
        assert!(check_proxy_navigation(&state.config, &AuthMethod::Session, &request).is_err());
        for site in ["none", "same-origin"] {
            let request = Request::builder()
                .header("sec-fetch-site", site)
                .body(Body::empty())
                .unwrap();
            assert!(check_proxy_navigation(&state.config, &AuthMethod::Session, &request).is_ok());
        }
    }

    #[tokio::test]
    async fn domain_alias_csrf_only_trusts_explicit_browser_origins() {
        use tower::ServiceExt;
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.frontend_url = "https://new.example".into();
        for aliases in [false, true] {
            state.config.domain_aliases.frontend_urls = if aliases {
                vec!["https://old.example".into()]
            } else {
                vec![]
            };
            let app = axum::Router::new()
                .route("/test", axum::routing::post(|| async {}))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    browser_csrf_middleware,
                ));
            for origin in [
                "https://new.example",
                "https://old.example",
                "https://old.example.evil",
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/test")
                            .header("Origin", origin)
                            .header("Cookie", "nyx_session=present")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status().is_success(),
                    origin == "https://new.example" || (aliases && origin == "https://old.example")
                );
            }
        }
    }

    #[test]
    fn unsafe_method_matrix_matches_browser_csrf_rules() {
        for method in [Method::GET, Method::HEAD, Method::OPTIONS, Method::TRACE] {
            assert!(!is_unsafe_method(&method), "{method} should be safe");
        }

        for method in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::CONNECT,
        ] {
            assert!(is_unsafe_method(&method), "{method} should be unsafe");
        }
    }

    #[test]
    fn parse_origin_extracts_origin_only() {
        assert_eq!(
            parse_origin("https://app.example.com/path?x=1"),
            Some("https://app.example.com".to_string())
        );
    }

    #[test]
    fn parse_origin_rejects_non_url_values() {
        assert_eq!(parse_origin("not a url"), None);
        assert_eq!(parse_origin("/relative/path"), None);
    }

    #[test]
    fn trusted_browser_origins_only_include_frontend_and_backend() {
        let allowed = allowed_origins("https://app.example.com", "https://auth.example.com", &[]);

        assert_eq!(allowed.len(), 2);
        assert!(allowed.contains("https://app.example.com"));
        assert!(allowed.contains("https://auth.example.com"));
    }

    #[test]
    fn trusted_browser_origins_include_csrf_trusted_origins() {
        let extras = vec![
            "https://other.example.com".to_string(),
            "https://third.example.com/".to_string(),
            "not a url".to_string(),
        ];
        let allowed = allowed_origins(
            "https://app.example.com",
            "https://auth.example.com",
            &extras,
        );

        assert!(allowed.contains("https://app.example.com"));
        assert!(allowed.contains("https://auth.example.com"));
        assert!(allowed.contains("https://other.example.com"));
        assert!(allowed.contains("https://third.example.com"));
        assert_eq!(allowed.len(), 4);
    }

    #[test]
    fn trusted_browser_origins_deduplicate_equivalent_origins() {
        let extras = vec![
            "https://app.example.com/extra-path".to_string(),
            "https://auth.example.com".to_string(),
        ];
        let allowed = allowed_origins(
            "https://app.example.com",
            "https://auth.example.com/",
            &extras,
        );

        assert_eq!(allowed.len(), 2);
        assert!(allowed.contains("https://app.example.com"));
        assert!(allowed.contains("https://auth.example.com"));
    }

    #[test]
    fn connector_csrf_exemption_is_limited_to_the_external_callback() {
        assert!(is_provider_callback_path("/api/v1/providers/callback"));
        assert!(!is_provider_callback_path(
            "/api/v1/providers/callback/continuation/8e1fcf2a-e679-4da2-9f54-2d90cd5f0085/confirm"
        ));
    }

    #[test]
    fn social_callback_path_is_exempt() {
        assert!(is_provider_callback_path(
            "/api/v1/auth/social/apple/callback"
        ));
        assert!(is_provider_callback_path(
            "/api/v1/auth/social/google/callback"
        ));
        assert!(!is_provider_callback_path("/api/v1/auth/social/google"));
    }

    #[test]
    fn social_callback_exemption_requires_exact_prefix_and_suffix_shape() {
        assert!(!is_provider_callback_path(
            "/api/v1/auth/social/google/callback/extra"
        ));
        assert!(!is_provider_callback_path("/auth/social/google/callback"));
    }

    #[test]
    fn browser_auth_cookie_detection_checks_session_and_legacy_access_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "theme=dark; nyx_session=abc123".parse().unwrap(),
        );
        assert!(has_browser_auth_cookie(&headers, false));

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "nyx_access_token=jwt; other=value".parse().unwrap(),
        );
        assert!(has_browser_auth_cookie(&headers, false));
    }

    #[test]
    fn browser_auth_cookie_detection_ignores_malformed_and_similar_cookie_names() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "nyx_session_extra=abc; flag; other=value".parse().unwrap(),
        );
        assert!(!has_browser_auth_cookie(&headers, false));
    }

    #[test]
    fn bearer_only_requests_do_not_look_like_browser_requests() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer test-token".parse().unwrap());

        assert!(!looks_like_browser_request(&headers));
        assert!(!has_browser_auth_cookie(&headers, false));
    }

    #[test]
    fn cross_origin_bearer_without_cookies_bypasses_csrf() {
        // A third-party SPA sends Origin + Authorization: Bearer but no cookies.
        // This is safe because Bearer tokens are not ambient credentials.
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ORIGIN,
            "https://other-app.example.com".parse().unwrap(),
        );
        headers.insert(header::AUTHORIZATION, "Bearer oauth-token".parse().unwrap());

        assert!(looks_like_browser_request(&headers));
        assert!(!has_browser_auth_cookie(&headers, false));
        // No auth cookies → CSRF middleware skips → request proceeds
    }

    #[test]
    fn api_key_only_requests_do_not_look_like_browser_requests() {
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "nyx_k_test".parse().unwrap());

        assert!(!looks_like_browser_request(&headers));
        assert!(!has_browser_auth_cookie(&headers, false));
    }

    #[test]
    fn origin_header_marks_request_as_browser_originated() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://app.example.com".parse().unwrap());

        assert!(looks_like_browser_request(&headers));
        assert_eq!(
            extract_request_origin(&headers),
            Some("https://app.example.com".to_string())
        );
    }

    #[test]
    fn fetch_metadata_headers_mark_request_as_browser_originated() {
        for name in ["sec-fetch-site", "sec-fetch-mode", "sec-fetch-dest"] {
            let mut headers = HeaderMap::new();
            headers.insert(name, "same-origin".parse().unwrap());
            assert!(looks_like_browser_request(&headers), "{name} should match");
        }
    }

    #[test]
    fn extract_request_origin_prefers_origin_over_referer() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://app.example.com".parse().unwrap());
        headers.insert(
            header::REFERER,
            "https://other.example.com/path".parse().unwrap(),
        );

        assert_eq!(
            extract_request_origin(&headers),
            Some("https://app.example.com".to_string())
        );
    }

    #[test]
    fn extract_request_origin_falls_back_to_referer_origin() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::REFERER,
            "https://app.example.com/path?token=secret".parse().unwrap(),
        );

        assert_eq!(
            extract_request_origin(&headers),
            Some("https://app.example.com".to_string())
        );
    }
}

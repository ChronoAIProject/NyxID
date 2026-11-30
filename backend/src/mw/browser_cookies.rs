//! Enforce the browser host and preserve cookie names on incoming requests.
use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::{ConnectInfo, OriginalUri, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use mongodb::{
    Collection, Database,
    bson::{Document, doc},
    options::WriteConcern,
};
use url::Url;

use crate::{AppState, config::AppConfig, errors::AppResult};

const PREFIX: &str = "__Host-";
pub(crate) const SESSION_COOKIE: &str = "__Host-nyx_session";
const SESSIONS: &str = crate::models::session::COLLECTION_NAME;
const MIGRATION: &str = "browser-session-isolation-v1";

/// Read-only effective configuration resolution, before lifecycle admission.
pub async fn resolve_configuration(
    db: &Database,
    config: &mut AppConfig,
) -> AppResult<Option<Document>> {
    let db = crate::services::transaction_service::durable_database(db);
    let marker = db
        .collection::<Document>("browser_auth_migrations")
        .find_one(doc! {"_id": MIGRATION})
        .await?;
    apply_marker(config, marker.as_ref())?;
    // A missing flag is allowed only when the database supplies durable opt-in.
    // Validate fresh opt-in before any marker or key initialization is written.
    config.browser_sso.validate(config);
    Ok(marker)
}

fn apply_marker(config: &mut AppConfig, marker: Option<&Document>) -> AppResult<()> {
    if let Some(marker) = marker {
        config.browser_sso.cutover_at = Some(*marker.get_datetime("cutover_at").map_err(|_| {
            crate::errors::AppError::Internal("Invalid browser cutover marker".into())
        })?);
        config.browser_sso.isolated_cookies = true;
    }
    Ok(())
}

#[cfg(test)]
pub async fn initialize(db: &Database, config: &mut AppConfig) -> AppResult<()> {
    let marker = resolve_configuration(db, config).await?;
    initialize_resolved(db, config, marker).await
}

/// Serving startup only. Provisioning commands must never activate cutover.
pub async fn initialize_resolved(
    db: &Database,
    config: &mut AppConfig,
    mut marker: Option<Document>,
) -> AppResult<()> {
    let db = crate::services::transaction_service::durable_database(db);
    let migrations: Collection<Document> = db.collection("browser_auth_migrations");
    if !config.browser_sso.isolated_cookies {
        // Activation by another process during startup must still be observed.
        marker = migrations.find_one(doc! {"_id": MIGRATION}).await?;
        apply_marker(config, marker.as_ref())?;
        if marker.is_none() {
            return Ok(());
        }
        config.browser_sso.validate(config);
    }
    if marker.is_none() {
        marker = migrations
            .find_one_and_update(
                doc! {"_id": MIGRATION},
                doc! {"$setOnInsert": {"cutover_at": bson::DateTime::now()}},
            )
            .upsert(true)
            .return_document(mongodb::options::ReturnDocument::After)
            .await?;
    }
    let marker = marker.ok_or_else(|| {
        crate::errors::AppError::Internal("Missing browser cutover marker".into())
    })?;
    let cutover = *marker
        .get_datetime("cutover_at")
        .map_err(|_| crate::errors::AppError::Internal("Invalid browser cutover marker".into()))?;
    config.browser_sso.cutover_at = Some(cutover);

    if !marker.contains_key("retired_at") {
        // Preserve the session IDs and lifetimes used by programmatic JWTs.
        // Destruction of the old cookie digest also protects existing rows
        // from an older reader that authenticates by the digest alone.
        db.collection::<Document>(SESSIONS).update_many(
            doc! {"created_at": {"$lte": cutover}, "token_hash": {"$ne": "retired-browser-session"}},
            doc! {"$set": {"token_hash": "retired-browser-session"}},
        ).write_concern(WriteConcern::majority()).await?;
        migrations
            .update_one(
                doc! {"_id": MIGRATION},
                doc! {"$set": {"retired_at": bson::DateTime::now()}},
            )
            .await?;
    }
    Ok(())
}

pub fn authorize_url(config: &AppConfig) -> String {
    format!(
        "{}/oauth/authorize",
        config.frontend_url.trim_end_matches('/')
    )
}

fn authority_matches(raw: Option<&str>, origin: &str) -> bool {
    let (Some(raw), Ok(origin)) = (raw, Url::parse(origin)) else {
        return false;
    };
    Url::parse(&format!("https://{raw}")).is_ok_and(|request| request.origin() == origin.origin())
}

fn transaction_cookie(name: &str) -> bool {
    matches!(
        name,
        "nyx_mfa_challenge"
            | "nyx_social_state"
            | "nyx_social_client"
            | "nyx_social_redirect"
            | "nyx_social_nonce"
            | "nyx_social_invite"
            | "nyx_social_return_to"
    ) || name.starts_with("nyx_approval_")
}

fn isolated_cookie(name: &str) -> bool {
    name == crate::mw::auth::SESSION_COOKIE_NAME || transaction_cookie(name)
}

fn cookie_pairs(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim()))
}

pub(crate) fn unique_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = cookie_pairs(headers)
        .filter(|(key, _)| *key == name)
        .map(|(_, value)| value);
    let value = values.next()?;
    (!value.is_empty() && values.next().is_none()).then_some(value)
}

pub(crate) fn read_cookie<'a>(
    headers: &'a HeaderMap,
    name: &str,
    isolated: bool,
) -> Option<&'a str> {
    if isolated {
        unique_cookie(headers, &format!("{PREFIX}{name}"))
    } else {
        cookie_pairs(headers)
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
    }
}

fn filter_request_cookies(headers: &mut HeaderMap, frontend: bool, native_callback: bool) {
    let kept = cookie_pairs(headers)
        .filter(|(name, _)| {
            !isolated_cookie(name)
                && !matches!(*name, "nyx_access_token" | "nyx_refresh_token")
                && (frontend
                    || name.strip_prefix(PREFIX).is_none_or(|name| {
                        if isolated_cookie(name) {
                            native_callback && name.starts_with("nyx_social_")
                        } else {
                            name != "nyx_browser_sso"
                        }
                    }))
        })
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    headers.remove(header::COOKIE);
    if !kept.is_empty()
        && let Ok(value) = HeaderValue::from_str(&kept)
    {
        headers.insert(header::COOKIE, value);
    }
}

pub(crate) fn require_frontend(
    config: &AppConfig,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> AppResult<()> {
    let trusted = super::rate_limit::is_trusted_proxy(peer.ip(), &config.trusted_proxy_ips);
    if config.browser_sso.isolated_cookies
        && !authority_matches(
            super::cookie_domain::request_authority(headers, trusted),
            &config.frontend_url,
        )
    {
        return Err(crate::errors::AppError::Forbidden(
            "Browser sign-in requires the NyxID browser origin".into(),
        ));
    }
    Ok(())
}

fn translate_response_cookies(
    headers: &mut HeaderMap,
    frontend: bool,
    native: bool,
    domains: &[String],
) {
    let cookies = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    headers.remove(header::SET_COOKIE);
    for cookie in cookies {
        let Some((first, attributes)) =
            cookie.to_str().ok().and_then(|value| value.split_once(';'))
        else {
            headers.append(header::SET_COOKIE, cookie);
            continue;
        };
        let Some((name, value)) = first.split_once('=') else {
            continue;
        };
        let is_translated = isolated_cookie(name);
        let legacy_token = matches!(name, "nyx_access_token" | "nyx_refresh_token");
        if !is_translated && !legacy_token {
            headers.append(header::SET_COOKIE, cookie);
            continue;
        }
        if is_translated && (frontend || (native && name.starts_with("nyx_social_"))) {
            let attributes = attributes
                .split(';')
                .map(str::trim)
                .filter(|part| {
                    let part = part.to_ascii_lowercase();
                    !(part.starts_with("path=") || part.starts_with("domain=") || part == "secure")
                })
                .collect::<Vec<_>>()
                .join("; ");
            if let Ok(prefixed) = HeaderValue::from_str(&format!(
                "{PREFIX}{name}={value}; {attributes}; Path=/; Secure"
            )) {
                headers.append(header::SET_COOKIE, prefixed);
            }
        }
        if frontend || (native && name.starts_with("nyx_social_")) {
            let path = attributes
                .split(';')
                .map(str::trim)
                .find_map(|part| part.strip_prefix("Path="))
                .unwrap_or("/");
            for domain in
                std::iter::once(None).chain(domains.iter().map(|domain| Some(domain.as_str())))
            {
                if let Ok(cleanup) =
                    crate::handlers::auth::clear_cookie(name, path, true, domain).parse()
                {
                    headers.append(header::SET_COOKIE, cleanup);
                }
            }
        }
    }
}

fn sensitive_entry(path: &str) -> bool {
    path.starts_with("/api/v1/auth/browser-sso/")
        || path.starts_with("/api/v1/auth/social/")
        || path == "/oauth/authorize"
}

pub async fn middleware(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let config = &state.config;
    let uri = request
        .extensions()
        .get::<OriginalUri>()
        .map(|uri| &uri.0)
        .unwrap_or_else(|| request.uri());
    let path = uri.path();
    let authorize = path == "/oauth/authorize"
        && request.method() == Method::GET
        && !crate::handlers::oauth::accepts_json(request.headers())
        && !request.headers().contains_key(header::AUTHORIZATION)
        && !request.headers().contains_key("x-api-key");
    if !config.browser_sso.isolated_cookies && !authorize {
        return next.run(request).await;
    }
    let trusted = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| {
            super::rate_limit::is_trusted_proxy(peer.ip(), &config.trusted_proxy_ips)
        });
    let authority = super::cookie_domain::request_authority(request.headers(), trusted);
    let frontend = authority_matches(authority, &config.frontend_url);
    let api_origin = config
        .accepted_base_urls()
        .find(|origin| authority_matches(authority, origin));
    let social = path.starts_with("/api/v1/auth/social/");
    let native_start = social
        && (path.ends_with("/mobile-code")
            || uri.query().is_some_and(|query| {
                url::form_urlencoded::parse(query.as_bytes())
                    .any(|(name, value)| name == "client" && value == "mobile")
            }));
    let social_callback = social && path.ends_with("/callback");
    let standalone = path.starts_with("/nodes/") && path.ends_with("/accept");

    if !frontend
        && (api_origin.is_some() || (authorize && authority_matches(authority, &config.jwt_issuer)))
        && request.method() == Method::GET
        && (authorize || standalone || (social && !native_start && !social_callback))
    {
        let target = format!(
            "{}{}",
            config.frontend_url.trim_end_matches('/'),
            uri.path_and_query().map_or(path, |value| value.as_str())
        );
        return private_response((StatusCode::FOUND, [(header::LOCATION, target)]).into_response());
    }
    if !config.browser_sso.isolated_cookies {
        return next.run(request).await;
    }
    if !frontend
        && (path.starts_with("/api/v1/auth/browser-sso/")
            || path.starts_with("/api/v1/auth/approval/")
            || path == "/api/v1/auth/approval"
            || matches!(
                path,
                "/api/v1/auth/device/poll-web"
                    | "/api/v1/auth/device/v2/poll-web"
                    | "/api/v1/auth/mfa/cancel"
            )
            || (social && api_origin.is_none()))
    {
        return private_response(StatusCode::NOT_FOUND.into_response());
    }
    let native_social = api_origin.is_some() && (native_start || social_callback);
    let sensitive = sensitive_entry(path);
    if social
        && let Some(origin) = frontend
            .then_some(config.frontend_url.as_str())
            .or(api_origin)
    {
        request
            .extensions_mut()
            .insert(super::cookie_domain::SocialCallbackOrigin(
                origin.to_owned(),
            ));
    }
    filter_request_cookies(request.headers_mut(), frontend, native_social);
    let mut response = next.run(request).await;
    translate_response_cookies(
        response.headers_mut(),
        frontend,
        native_social,
        &config.browser_sso.cleanup_domains,
    );
    if sensitive {
        private_response(response)
    } else {
        response
    }
}

pub fn private_response(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, middleware};
    use tower::ServiceExt;

    #[test]
    fn prefixed_reader_ignores_legacy_and_duplicates_and_preserves_apple_policy() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            "nyx_session=legacy; __Host-nyx_social_nonce=nonce"
                .parse()
                .unwrap(),
        );
        headers.append(
            header::COOKIE,
            "__Host-nyx_session=one; __Host-nyx_session=two"
                .parse()
                .unwrap(),
        );
        filter_request_cookies(&mut headers, true, false);
        assert!(
            !headers[header::COOKIE]
                .to_str()
                .unwrap()
                .contains("nyx_session=legacy")
        );
        assert!(
            headers[header::COOKIE]
                .to_str()
                .unwrap()
                .contains("__Host-nyx_session=one")
        );
        assert_eq!(unique_cookie(&headers, SESSION_COOKIE), None);
        assert_eq!(
            read_cookie(&headers, "nyx_social_nonce", true),
            Some("nonce")
        );
        assert_eq!(read_cookie(&headers, "nyx_social_nonce", false), None);
        let mut native = headers.clone();
        filter_request_cookies(&mut native, false, true);
        assert_eq!(native[header::COOKIE], "__Host-nyx_social_nonce=nonce");

        headers.append(
            header::SET_COOKIE,
            "nyx_social_state=proof; Path=/api/v1/auth/social; SameSite=None; HttpOnly"
                .parse()
                .unwrap(),
        );
        translate_response_cookies(&mut headers, true, false, &[]);
        assert_eq!(
            headers[header::SET_COOKIE],
            "__Host-nyx_social_state=proof; SameSite=None; HttpOnly; Path=/; Secure"
        );
    }

    #[tokio::test]
    async fn browser_authorization_redirect_preserves_query_and_csrf_reads_split_cookie_lines() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.browser_sso.isolated_cookies = true;
        state.config.frontend_url = "https://browser.example.test:8443".into();
        state.config.base_url = "https://api.example.test".into();
        state.config.jwt_issuer = "https://legacy.example.test".into();
        let browser = middleware::from_fn_with_state(state.clone(), super::middleware);
        let csrf =
            middleware::from_fn_with_state(state.clone(), crate::mw::csrf::browser_csrf_middleware);
        let app = Router::new()
            .route(
                "/oauth/authorize",
                axum::routing::get(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/api/v1/auth/logout",
                axum::routing::post(|| async { StatusCode::NO_CONTENT }),
            )
            .layer(browser)
            .layer(csrf);
        let uri = "/oauth/authorize?state=a%2Bb&resource=x&resource=y&prompt=none";
        for host in ["api.example.test", "legacy.example.test"] {
            let redirect = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header(header::HOST, host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(redirect.status(), StatusCode::FOUND);
            assert_eq!(
                redirect.headers()[header::LOCATION],
                format!("https://browser.example.test:8443{uri}")
            );
        }
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/logout")
                    .header(header::HOST, "browser.example.test:8443")
                    .header(header::ORIGIN, "https://sibling.example.test")
                    .header(header::COOKIE, "theme=dark")
                    .header(header::COOKIE, "__Host-nyx_session=proof")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn read_only_resolution_preserves_provisioning_and_rejects_bad_fresh_configuration() {
        use futures::FutureExt;
        use std::panic::AssertUnwindSafe;
        let db = crate::test_utils::connect_test_database("browser_cookie_prepare")
            .await
            .unwrap();
        let mut config = crate::test_utils::test_app_config();
        config.frontend_url = "https://browser.example.test/".into();
        config.base_url = "https://api.example.test".into();
        config.jwt_issuer = "https://issuer.example.test".into();
        config.browser_sso.isolated_cookies = true;
        config.browser_sso.restricted_client_id = Some(uuid::Uuid::new_v4().to_string());
        let legacy = crate::services::token_service::create_session(
            &db,
            &uuid::Uuid::new_v4().to_string(),
            None,
            None,
        )
        .await
        .unwrap();
        let before = db
            .collection::<Document>(SESSIONS)
            .find_one(doc! {"_id": &legacy.session_id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            resolve_configuration(&db, &mut config)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.collection::<Document>("browser_auth_migrations")
                .find_one(doc! {})
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.collection::<Document>(SESSIONS)
                .find_one(doc! {"_id": &legacy.session_id})
                .await
                .unwrap()
                .unwrap(),
            before
        );
        let valid = config.clone();
        for case in 0..3 {
            let mut bad = valid.clone();
            match case {
                0 => bad.browser_sso.isolated_cookies = false,
                1 => bad.frontend_url = "http://browser.example.test".into(),
                _ => bad.cookie_domain = Some(".example.test".into()),
            }
            assert!(
                AssertUnwindSafe(resolve_configuration(&db, &mut bad))
                    .catch_unwind()
                    .await
                    .is_err()
            );
            assert!(
                db.collection::<Document>("browser_auth_migrations")
                    .find_one(doc! {})
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn simultaneous_cutovers_share_the_committed_marker_and_restore_configured_roles() {
        let db = crate::test_utils::connect_test_database("browser_cookie_race")
            .await
            .unwrap();
        let mut first = crate::test_utils::test_app_config();
        first.frontend_url = "https://browser.example.test/".into();
        first.base_url = "https://api.example.test".into();
        first.jwt_issuer = "https://issuer.example.test".into();
        first.browser_sso.isolated_cookies = true;
        first.browser_sso.restricted_client_id = Some(uuid::Uuid::new_v4().to_string());
        let mut second = first.clone();
        let a = resolve_configuration(&db, &mut first).await.unwrap();
        let b = resolve_configuration(&db, &mut second).await.unwrap();
        assert!(a.is_none() && b.is_none());
        let (a, b) = tokio::join!(
            initialize_resolved(&db, &mut first, a),
            initialize_resolved(&db, &mut second, b)
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(first.browser_sso.cutover_at, second.browser_sso.cutover_at);
        first.browser_sso.isolated_cookies = false;
        first.browser_sso.cutover_at = None;
        initialize(&db, &mut first).await.unwrap();
        assert_eq!(first.browser_sso.cutover_at, second.browser_sso.cutover_at);
        assert!(first.browser_sso.isolated_cookies);
        // Repeat with a configured RP; its local user roles come from USERS.
        first.browser_sso.restricted_client_id = None;
        first.browser_sso.isolated_cookies = false;
        first.browser_sso.upstream = Some(crate::config::browser_sso::Upstream {
            issuer: "https://upstream.example.test".into(),
            browser_origin: Url::parse("https://upstream.example.test").unwrap(),
            client_id: uuid::Uuid::new_v4().to_string(),
            client_secret: zeroize::Zeroizing::new(
                "synthetic-client-secret-at-least-32-bytes".into(),
            ),
            status_max_age_secs: 300,
            http: reqwest::Client::new(),
        });
        initialize(&db, &mut first).await.unwrap();
        assert!(first.browser_sso.isolated_cookies);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn durable_cutover_retires_older_digests_and_reloads_when_the_flag_is_off() {
        let Some(db) = crate::test_utils::connect_test_database("browser_cookie_cutover").await
        else {
            return;
        };
        let mut config = crate::test_utils::test_app_config();
        config.frontend_url = "https://browser.example.test".into();
        config.base_url = "https://api.example.test".into();
        config.jwt_issuer = "https://issuer.example.test".into();
        let user = uuid::Uuid::new_v4().to_string();
        let legacy = crate::services::token_service::create_session(&db, &user, None, None)
            .await
            .unwrap();
        config.browser_sso.isolated_cookies = true;
        initialize(&db, &mut config).await.unwrap();
        let cutoff = config.browser_sso.cutover_at;
        assert_eq!(
            db.collection::<Document>(SESSIONS)
                .find_one(doc! {"_id": &legacy.session_id})
                .await
                .unwrap()
                .unwrap()
                .get_str("token_hash")
                .unwrap(),
            "retired-browser-session"
        );
        config.browser_sso.isolated_cookies = false;
        config.browser_sso.cutover_at = None;
        initialize(&db, &mut config).await.unwrap();
        assert!(config.browser_sso.isolated_cookies);
        assert_eq!(config.browser_sso.cutover_at, cutoff);
        db.drop().await.unwrap();
    }
}

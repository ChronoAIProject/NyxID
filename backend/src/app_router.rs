use std::{
    convert::Infallible,
    sync::Arc,
    task::{Context, Poll},
};

use axum::{
    Router,
    extract::{DefaultBodyLimit, Extension, Request},
    http::{Method, header},
    middleware as axum_mw,
    response::Response,
    routing::Route,
};
use futures::future::Either;
use tower::{Layer, Service, layer::layer_fn};
use tower_http::cors::{
    AllowCredentials, AllowHeaders, AllowMethods, AllowOrigin, Cors, CorsLayer,
};

use crate::{AppState, config::AppConfig, handlers, mw, routes, turn_trace};

pub(crate) fn build(state: AppState) -> Router {
    let config = &state.config;
    let allowed_origins = configured_cors_origins(config);
    tracing::info!(
        origins = ?allowed_origins.iter().map(|h| h.to_str().unwrap_or("?")).collect::<Vec<_>>(),
        "CORS allowed origins"
    );

    let cors = private_cors(allowed_origins);

    // Create rate limiters
    let global_rate_limiter = mw::rate_limit::create_rate_limiter(
        state.db.clone(),
        config.rate_limit_per_second,
        config.rate_limit_burst,
    );
    let per_ip_rate_limiter = mw::rate_limit::create_per_ip_rate_limiter(
        state.db.clone(),
        "global_ip",
        config.rate_limit_per_ip_per_second,
        1,
    );

    let (public_oauth, private_api) = routes::build_router_with_state(state.clone());

    let csrf_state = state.clone();
    let private_api = private_api
        .layer(layer_fn(move |inner| PrivateCors(cors.layer(inner))))
        .layer(axum_mw::from_fn_with_state(
            csrf_state,
            mw::csrf::browser_csrf_middleware,
        ));
    let device_code_rate_limiters = mw::rate_limit::DeviceCodeRateLimiters {
        per_ip: state.device_code_ip_limiter.clone(),
        per_pubkey: state.device_code_pubkey_limiter.clone(),
        db: Some(state.db.clone()),
        trusted_proxies: Arc::new(state.config.trusted_proxy_ips.clone()),
    };
    let trusted_proxy_ranges = Arc::new(state.config.trusted_proxy_ips.clone());
    let rate_limit_exempt_ips =
        mw::rate_limit::RateLimitExemptIps(Arc::new(state.config.rate_limit_exempt_ips.clone()));

    // Global response-header policy (security headers + the SSE
    // anti-buffering mark) wraps the FULLY MERGED router, so every route
    // inherits it — public OAuth, `/api/v1`, proxy, LLM gateway, `/mcp`.
    // Applying it to one branch, or merging a router after it, would
    // silently exempt those routes.
    let public_backend_url = state.config.base_url.clone();
    let shutdown = state.shutdown.clone();
    let pools = state.pools.clone();
    let metrics = state
        .config
        .metrics_bind_addr
        .as_ref()
        .map(|_| state.jobs.requests.clone());
    // Enclose both CSRF layers and the host/alias cookie policy. All inner
    // handlers and credential fences see the same logical names.
    let app = public_oauth.merge(private_api);
    let app = if config.browser_sso.cookie_namespace.is_some() {
        app.layer(axum_mw::from_fn_with_state(
            state.clone(),
            mw::browser_cookies::namespace::middleware,
        ))
    } else {
        app
    };
    let app = app
        .with_state(state)
        .layer(DefaultBodyLimit::max(1_048_576))
        .layer(axum_mw::from_fn_with_state::<
            _,
            _,
            (
                axum::extract::State<mw::rate_limit::DeviceCodeRateLimiters>,
                axum::http::Request<axum::body::Body>,
            ),
        >(
            device_code_rate_limiters,
            mw::rate_limit::device_code_rate_limit_middleware,
        ))
        .layer(axum_mw::from_fn(mw::rate_limit::rate_limit_middleware))
        .layer(axum_mw::from_fn_with_state(pools, admit_request))
        // Derive `TelemetryContext` from the `X-NyxID-Client` headers on
        // every request and stash it in request extensions so handlers
        // can read it when they emit events. Header-only; the
        // `surface="agent"` override for api-key auth happens at emit
        // time in `emit_event` (see `docs/TELEMETRY.md` §5.1).
        .layer(axum_mw::from_fn(mw::telemetry::telemetry_mw))
        .layer(Extension(per_ip_rate_limiter))
        .layer(Extension(global_rate_limiter))
        .layer(Extension(trusted_proxy_ranges))
        .layer(Extension(rate_limit_exempt_ips));
    let app = mw::request_metrics::with_request_trace(app, metrics);
    let app = app.layer(axum_mw::from_fn(mw::assistant_trace::assistant_trace));
    // Wrap last so early middleware errors (including rate limits) receive
    // the same deployment-controlled policy as handler responses.
    mw::security_headers::with_response_headers_for_origin(app, &public_backend_url)
        .expect("BASE_URL must be a valid public HTTP(S) URL without credentials")
        .layer(axum_mw::from_fn_with_state(shutdown, mw::shutdown::track))
        .layer(axum_mw::map_request(handlers::proxy::ingress::stamp))
}

async fn admit_request(
    axum::extract::State(pools): axum::extract::State<crate::db::Monitor>,
    request: Request,
    next: axum_mw::Next,
) -> Response {
    use axum::response::IntoResponse;
    if !matches!(request.uri().path(), "/health" | "/ready") && pools.locally_stalled() {
        return crate::errors::AppError::ServerBusy.into_response();
    }
    next.run(request).await
}

#[derive(Clone)]
struct PrivateCors(Cors<Route>);

impl Service<Request> for PrivateCors {
    type Response = Response;
    type Error = Infallible;
    type Future =
        Either<<Route as Service<Request>>::Future, <Cors<Route> as Service<Request>>::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Service::<Request>::poll_ready(&mut self.0, cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        // tower-http terminates every OPTIONS request. Discovery needs the
        // same ready inner route so its authentication and handler can run.
        if request.method() == Method::OPTIONS
            && request.uri().path() == "/api/v1/billing/sandboxes/usage-events"
            && !request.headers().contains_key(header::ORIGIN)
            && !request
                .headers()
                .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
        {
            Either::Left(self.0.get_mut().call(request))
        } else {
            Either::Right(self.0.call(request))
        }
    }
}

pub(super) fn configured_cors_origins(
    config: &AppConfig,
) -> std::collections::HashSet<axum::http::HeaderValue> {
    // Build set of allowed CORS origins: frontend_url + any extra from CORS_ALLOWED_ORIGINS
    let mut allowed_origins: std::collections::HashSet<axum::http::HeaderValue> =
        std::collections::HashSet::new();
    allowed_origins.insert(config.frontend_url.parse().expect("Invalid FRONTEND_URL"));
    for origin in config
        .cors_allowed_origins
        .iter()
        .chain(&config.domain_aliases.frontend_urls)
    {
        if let Ok(hv) = origin.parse() {
            allowed_origins.insert(hv);
        } else {
            tracing::warn!(origin, "Ignoring invalid CORS_ALLOWED_ORIGINS entry");
        }
    }
    allowed_origins
}

pub(super) fn private_cors(
    allowed_origins: std::collections::HashSet<axum::http::HeaderValue>,
) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            allowed_origins.contains(origin)
        }))
        .allow_methods(AllowMethods::list([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
            axum::http::Method::PATCH,
            axum::http::Method::OPTIONS,
        ]))
        .allow_headers(AllowHeaders::list([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            axum::http::header::ACCEPT,
            axum::http::header::ORIGIN,
            axum::http::header::COOKIE,
            "DPoP".parse().unwrap(),
            "X-User-Email".parse().unwrap(),
            "X-User-Display-Name".parse().unwrap(),
            "X-API-Key".parse().unwrap(),
            "Idempotency-Key".parse().unwrap(),
            "X-NyxID-Client".parse().unwrap(),
            "X-NyxID-Client-Version".parse().unwrap(),
            "X-NyxID-Chat-Capabilities".parse().unwrap(),
            "X-NyxID-Analytics".parse().unwrap(),
            "X-NyxID-Analytics-Account".parse().unwrap(),
            "X-NyxID-Web-Pageview".parse().unwrap(),
            "DNT".parse().unwrap(),
            "X-NyxID-Account-Deletion-Policy".parse().unwrap(),
        ]))
        .expose_headers([
            axum::http::HeaderName::from_static(handlers::oauth_app_consent::ACCESS_HEADER),
            axum::http::HeaderName::from_static(mw::assistant_trace::TRACE_HEADER),
            axum::http::HeaderName::from_static("x-nyxid-conversation-id"),
            axum::http::HeaderName::from_static("x-nyxid-turn-id"),
            axum::http::HeaderName::from_static(handlers::invocation_diagnostics::HANDLE_HEADER),
            axum::http::HeaderName::from_static(handlers::invocation_diagnostics::EXPIRES_HEADER),
            axum::http::HeaderName::from_static(turn_trace::REQUEST_HEADER),
        ])
        .allow_credentials(AllowCredentials::predicate(|_, request| {
            request.uri.path() != "/api/v1/public/skill-templates"
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::coordination_service::TEST_RATE_WINDOW_NOW;
    use crate::test_utils::{connect_test_database, test_app_config, test_app_state_with_config};
    use axum::{body::Body, extract::ConnectInfo, http::StatusCode};
    use std::{cell::Cell, net::SocketAddr};
    use tower::ServiceExt;

    async fn request_status(app: &Router, peer: &str) -> StatusCode {
        let request = Request::get("/favicon.svg")
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn per_ip_limit_is_independent_of_global_burst() {
        let db = connect_test_database("router_ip_limit").await.unwrap();
        let mut config = test_app_config();
        config.rate_limit_per_second = 1;
        config.rate_limit_burst = 100;
        config.rate_limit_per_ip_per_second = 2;
        config.trusted_proxy_ips = vec!["10.0.0.1".parse().unwrap()];
        config.rate_limit_exempt_ips = vec!["192.0.2.3".parse().unwrap()];
        let app = build(test_app_state_with_config(db.clone(), config.clone()));
        let first = "192.0.2.1:80";
        let second = "192.0.2.2:80";
        TEST_RATE_WINDOW_NOW
            .scope(Cell::new(mongodb::bson::DateTime::now()), async {
                assert_eq!(request_status(&app, first).await, StatusCode::OK);
                assert_eq!(request_status(&app, first).await, StatusCode::OK);
                assert_eq!(
                    request_status(&app, first).await,
                    StatusCode::TOO_MANY_REQUESTS
                );
                assert_eq!(request_status(&app, second).await, StatusCode::OK);
            })
            .await;

        config.rate_limit_burst = 0;
        let app = build(test_app_state_with_config(db, config));
        assert_eq!(
            request_status(&app, second).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(request_status(&app, "192.0.2.3:80").await, StatusCode::OK);
    }
}

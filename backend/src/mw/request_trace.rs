//! HTTP diagnostics use the route registered with the router.
use std::{
    cell::Cell,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Body,
    extract::{MatchedPath, OriginalUri},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    response::Response,
};
use hyper::body::Body as _;
use tokio::time::Instant;

use crate::services::job_health::{Jobs, mongo};
use crate::slow_log::WarningLimiter;

pub(crate) mod model;

pub(crate) const MAX_SERVICE_BYTES: usize = 100;

pub(crate) fn route_label(extensions: &axum::http::Extensions) -> &str {
    extensions
        .get::<MatchedPath>()
        .map_or("<unmatched>", MatchedPath::as_str)
}

fn expects_fast_headers(route: &str) -> bool {
    // Token exchange and sign-in callbacks can wait on an external provider.
    matches!(
        route,
        "/health" | "/ready" | "/api/v1/users/me" | "/api/v1/feature-flags"
    ) || route.starts_with("/api/v1/public/")
        || (route.starts_with("/api/v1/auth/") && !route.ends_with("/callback"))
        || route.starts_with("/.well-known/")
        || (route.starts_with("/oauth/") && route != "/oauth/token")
}

fn cf_ray(headers: &HeaderMap) -> Option<&HeaderValue> {
    let mut values = headers.get_all("cf-ray").iter();
    let value = values.next()?;
    if values.next().is_some() || !(1..=32).contains(&value.len()) {
        return None;
    }
    value
        .as_bytes()
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .then_some(value)
}

pub(super) static SLOW_REQUESTS: SlowRequestLog = SlowRequestLog::new(Duration::from_secs(1));

#[derive(Default)]
struct Phases {
    details: std::cell::RefCell<Option<Box<model::Details>>>,
    exchange_started_at: Cell<Option<std::time::Instant>>,
    exchange_db_start: Cell<mongo::Usage>,
    per_ip: Cell<Option<Duration>>,
    global: Cell<Option<Duration>>,
    flag_read: Cell<Option<Duration>>,
    authentication: Cell<Option<Duration>>,
    authentication_db: Cell<mongo::Usage>,
    connection_resolution: Cell<Option<Duration>>,
    connection_resolution_db: Cell<mongo::Usage>,
    credential_load: Cell<Option<Duration>>,
    credential_load_db: Cell<mongo::Usage>,
    execution_permission: Cell<Option<Duration>>,
    execution_permission_db: Cell<mongo::Usage>,
    assistant_admission: Cell<Option<Duration>>,
    assistant_admission_db: Cell<mongo::Usage>,
    billing_admission: Cell<Option<Duration>>,
    billing_admission_db: Cell<mongo::Usage>,
    funding_transaction: Cell<Option<Duration>>,
    funding_transaction_db: Cell<mongo::Usage>,
    assistant_revalidation: Cell<Option<Duration>>,
    assistant_revalidation_db: Cell<mongo::Usage>,
}

tokio::task_local! {
    static PHASES: Phases;
}

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    PerIp,
    Global,
    FlagRead,
    Authentication,
    ConnectionResolution,
    CredentialLoad,
    ExecutionPermission,
    AssistantAdmission,
    BillingAdmission,
    FundingTransaction,
    AssistantRevalidation,
}

impl Phase {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::PerIp => "per_ip",
            Self::Global => "global",
            Self::FlagRead => "flag_read",
            Self::Authentication => "authentication",
            Self::ConnectionResolution => "connection_resolution",
            Self::CredentialLoad => "credential_load",
            Self::ExecutionPermission => "execution_permission",
            Self::AssistantAdmission => "assistant_admission",
            Self::BillingAdmission => "billing_admission",
            Self::FundingTransaction => "funding_transaction",
            Self::AssistantRevalidation => "assistant_revalidation",
        }
    }
}

pub(crate) struct PhaseTimer {
    db_start: mongo::Usage,
    phase: Option<Phase>,
    start: Instant,
}

impl PhaseTimer {
    pub(crate) fn start(phase: Phase) -> Self {
        Self {
            phase: Some(phase),
            db_start: mongo::Usage::current(),
            start: Instant::now(),
        }
    }

    pub(crate) fn finish(mut self) -> u128 {
        let elapsed = self.start.elapsed();
        self.record(elapsed);
        elapsed.as_millis()
    }

    fn record(&mut self, elapsed: Duration) {
        let Some(phase) = self.phase.take() else {
            return;
        };
        let _ = PHASES.try_with(|phases| {
            let (total, database) = match phase {
                Phase::PerIp => (&phases.per_ip, None),
                Phase::Global => (&phases.global, None),
                Phase::FlagRead => (&phases.flag_read, None),
                Phase::Authentication => (&phases.authentication, Some(&phases.authentication_db)),
                Phase::ConnectionResolution => (
                    &phases.connection_resolution,
                    Some(&phases.connection_resolution_db),
                ),
                Phase::CredentialLoad => {
                    (&phases.credential_load, Some(&phases.credential_load_db))
                }
                Phase::ExecutionPermission => (
                    &phases.execution_permission,
                    Some(&phases.execution_permission_db),
                ),
                Phase::AssistantAdmission => (
                    &phases.assistant_admission,
                    Some(&phases.assistant_admission_db),
                ),
                Phase::BillingAdmission => (
                    &phases.billing_admission,
                    Some(&phases.billing_admission_db),
                ),
                Phase::FundingTransaction => (
                    &phases.funding_transaction,
                    Some(&phases.funding_transaction_db),
                ),
                Phase::AssistantRevalidation => (
                    &phases.assistant_revalidation,
                    Some(&phases.assistant_revalidation_db),
                ),
            };
            total.set(Some(total.get().unwrap_or_default() + elapsed));
            let Some(target) = database else { return };
            let mut usage = target.get();
            usage.add(self.db_start.since());
            target.set(usage);
        });
    }
}

impl Drop for PhaseTimer {
    fn drop(&mut self) {
        // Include the unfinished phase when the request is cancelled mid-call.
        if self.phase.is_some() {
            self.record(self.start.elapsed());
        }
    }
}

pub(crate) fn proxy_phases<F: Future>(request: F) -> impl Future<Output = F::Output> {
    mongo::scope(PHASES.scope(Phases::default(), request))
}

pub(crate) fn start_exchange() -> std::time::Instant {
    let started_at = std::time::Instant::now();
    let _ = PHASES.try_with(|p| {
        p.exchange_started_at.set(Some(started_at));
        p.exchange_db_start.set(mongo::Usage::current());
    });
    started_at
}

/// Carry the same wall clock and MongoDB baseline across a rebuilt request.
pub(crate) fn current_exchange_start() -> Option<std::time::Instant> {
    PHASES
        .try_with(|p| p.exchange_started_at.get())
        .ok()
        .flatten()
}

/// Freeze before forwarding. Only successful direct model SSE responses
/// publish this sample, after the headers reveal status and stream type.
pub(crate) fn admission_usage() -> Option<mongo::Usage> {
    PHASES.try_with(|p| p.exchange_db_start.get().since()).ok()
}

/// Keep missing phases out of distributions. The diagnostic log deliberately
/// rounds to milliseconds and reports zero for skipped phases.
pub(crate) fn observe_model_admission(jobs: &Jobs, admission: Option<mongo::Usage>) {
    let metrics = &jobs.assistant;
    let db = &jobs.mongodb.phases;
    let _ = PHASES.try_with(|p| {
        if let Some(usage) = admission {
            db.model_admission.observe(usage);
        }
        for (phase, timer, usage, db_timer) in [
            (
                &p.authentication,
                &metrics.model_auth,
                &p.authentication_db,
                &db.model_auth,
            ),
            (
                &p.connection_resolution,
                &metrics.connection_resolution,
                &p.connection_resolution_db,
                &db.connection_resolution,
            ),
            (
                &p.credential_load,
                &metrics.credential_load,
                &p.credential_load_db,
                &db.credential_load,
            ),
            (
                &p.execution_permission,
                &metrics.execution_permission,
                &p.execution_permission_db,
                &db.execution_permission,
            ),
            (
                &p.assistant_admission,
                &metrics.assistant_check,
                &p.assistant_admission_db,
                &db.assistant_check,
            ),
            (
                &p.billing_admission,
                &metrics.billing_admission,
                &p.billing_admission_db,
                &db.billing_admission,
            ),
            (
                &p.funding_transaction,
                &metrics.funding_transaction,
                &p.funding_transaction_db,
                &db.funding_transaction,
            ),
            (
                &p.assistant_revalidation,
                &metrics.assistant_revalidation,
                &p.assistant_revalidation_db,
                &db.assistant_revalidation,
            ),
        ] {
            if let Some(elapsed) = phase.get() {
                timer.observe(elapsed);
                db_timer.observe(usage.get());
            }
        }
    });
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ProxyTimings {
    pub total_ms: u64,
    pub authentication_ms: u64,
    pub connection_resolution_ms: u64,
    pub credential_load_ms: u64,
    pub execution_permission_ms: u64,
    pub assistant_admission_ms: u64,
    pub billing_admission_ms: u64,
    pub funding_transaction_ms: u64,
    pub assistant_revalidation_ms: u64,
    pub admission_other_ms: u64,
}

// Internal users of the shared relay may only have a total admission time.
impl From<u64> for ProxyTimings {
    fn from(total_ms: u64) -> Self {
        Self {
            total_ms,
            admission_other_ms: total_ms,
            ..Self::default()
        }
    }
}

impl ProxyTimings {
    pub(crate) fn snapshot(total_ms: u64) -> Self {
        let mut timings = PHASES
            .try_with(|p| {
                let ms = |time: &Cell<Option<Duration>>| {
                    time.get().unwrap_or_default().as_millis() as u64
                };
                Self {
                    authentication_ms: ms(&p.authentication),
                    connection_resolution_ms: ms(&p.connection_resolution),
                    credential_load_ms: ms(&p.credential_load),
                    execution_permission_ms: ms(&p.execution_permission),
                    assistant_admission_ms: ms(&p.assistant_admission),
                    billing_admission_ms: ms(&p.billing_admission),
                    funding_transaction_ms: ms(&p.funding_transaction),
                    assistant_revalidation_ms: ms(&p.assistant_revalidation),
                    ..Self::from(total_ms)
                }
            })
            .unwrap_or_else(|_| Self::from(total_ms));
        // Authentication precedes the interval. Credential loads and funding
        // transactions are nested in other phases.
        timings.admission_other_ms = total_ms.saturating_sub(
            timings.connection_resolution_ms
                + timings.execution_permission_ms
                + timings.assistant_admission_ms
                + timings.billing_admission_ms
                + timings.assistant_revalidation_ms,
        );
        timings
    }
}

pub(super) struct SlowRequestLog {
    threshold: Duration,
    limiter: WarningLimiter,
}

impl SlowRequestLog {
    const fn new(threshold: Duration) -> Self {
        Self {
            threshold,
            limiter: WarningLimiter::new(),
        }
    }

    pub(super) async fn observe<F: Future<Output = Response>>(
        &self,
        request: Request<Body>,
        run: impl FnOnce(Request<Body>) -> F,
    ) -> Response {
        let Some(route) = request
            .extensions()
            .get::<MatchedPath>()
            .filter(|route| {
                expects_fast_headers(route.as_str())
                    && request.method() != Method::CONNECT
                    && !request.headers().contains_key(header::UPGRADE)
            })
            .cloned()
        else {
            return run(request).await;
        };
        PHASES
            .scope(Phases::default(), async move {
                // The inner future drops its phase timers before this guard, while
                // the task-local recorder is still in scope.
                let mut guard = RequestGuard {
                    log: self,
                    start: Instant::now(),
                    wall_start: SystemTime::now(),
                    method: request.method().clone(),
                    route,
                    ray: cf_ray(request.headers()).cloned(),
                    completed: false,
                };
                let response = run(request).await;
                guard.completed = true;
                guard.warn(Some(&response));
                response
            })
            .await
    }
}

struct RequestGuard<'a> {
    log: &'a SlowRequestLog,
    start: Instant,
    wall_start: SystemTime,
    method: Method,
    route: MatchedPath,
    ray: Option<HeaderValue>,
    completed: bool,
}

impl RequestGuard<'_> {
    fn warn(&self, response: Option<&Response>) {
        let elapsed = self.start.elapsed();
        if elapsed < self.log.threshold
            || response.is_some_and(|response| {
                response.status() == StatusCode::SWITCHING_PROTOCOLS
                    || response.body().size_hint().exact().is_none()
                    || super::security_headers::response_is_sse(response.headers())
                    || response.headers().contains_key(header::CONTENT_DISPOSITION)
            })
        {
            return;
        }
        let Some(suppressed) = self.log.limiter.admit() else {
            return;
        };
        // `try_with`: this also runs from `Drop`, where a panic would abort.
        let _ = PHASES.try_with(|phases| {
            tracing::warn!(
                method = %self.method,
                route = self.route.as_str(),
                status = response.map(|r| r.status().as_u16()),
                headers_ms = elapsed.as_millis(),
                cf_ray = self.ray.as_ref().and_then(|value| value.to_str().ok()),
                outcome = if response.is_some() { "completed" } else { "cancelled" },
                start_unix_ms = self.wall_start.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
                rate_limit_per_ip_ms = phases.per_ip.get().map(|d| d.as_millis()),
                rate_limit_global_ms = phases.global.get().map(|d| d.as_millis()),
                flag_read_ms = phases.flag_read.get().map(|d| d.as_millis()),
                suppressed,
                "Request was slow"
            );
        });
    }
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.warn(None);
        }
    }
}

pub(crate) fn service_label<'a, B>(
    request: &'a Request<B>,
    route: &str,
    decoded: &'a mut [u8; MAX_SERVICE_BYTES],
) -> Option<&'a str> {
    let (prefix, parameters) = route.split_once('{')?;
    let (name, _) = parameters.split_once('}')?;
    match (prefix, name) {
        ("/api/v1/proxy/s/" | "/public/s/", "slug")
        | ("/api/v1/llm/", "provider_slug")
        | (
            "/api/v1/proxy/"
            | "/api/v1/proxy/nyxbot-voice/"
            | "/api/v1/proxy/services/"
            | "/api/v1/public-nyxbot/models/",
            "service_id",
        ) => {}
        _ => return None,
    }

    // MatchedPath includes the nesting prefix. Pair it with the original URI.
    let uri = request
        .extensions()
        .get::<OriginalUri>()
        .map_or(request.uri(), |uri| &uri.0);
    let segment = uri.path().strip_prefix(prefix)?.split('/').next()?;
    let service = decode_service(segment, decoded)?;
    if name == "service_id" {
        uuid::Uuid::try_parse(service).ok()?;
    } else if service.is_empty()
        || service.len() > MAX_SERVICE_BYTES
        || service
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return None;
    }
    Some(service)
}

// Decode into bounded scratch space so repeated percent-encoded services need no heap allocation.
// Like urlencoding::decode, preserve literal percent signs that do not start a valid escape.
fn decode_service<'a>(
    segment: &'a str,
    decoded: &'a mut [u8; MAX_SERVICE_BYTES],
) -> Option<&'a str> {
    if !segment.as_bytes().contains(&b'%') {
        return Some(segment);
    }
    let mut input = segment.as_bytes();
    let mut len = 0;
    while let Some((&byte, rest)) = input.split_first() {
        let out = decoded.get_mut(len)?;
        if byte == b'%'
            && let Some(pair) = rest.get(..2)
            && hex::decode_to_slice(pair, std::slice::from_mut(out)).is_ok()
        {
            input = &rest[2..];
        } else {
            *out = byte;
            input = rest;
        }
        len += 1;
    }
    std::str::from_utf8(&decoded[..len]).ok()
}

pub fn span<B>(request: &Request<B>) -> tracing::Span {
    let path = route_label(request.extensions());
    tracing::info_span!(
        "http_request",
        method = %request.method(),
        path = %path,
        service = service_label(request, path, &mut [0; MAX_SERVICE_BYTES]),
    )
}

#[cfg(test)]
mod tests {
    use super::{Phase, PhaseTimer, SlowRequestLog, cf_ray, expects_fast_headers};
    use crate::slow_log::capture_warnings;
    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use axum::{Router, body::Body, http::Request, middleware, routing::get};
    use std::time::Duration;
    use tower::ServiceExt;
    use tower_http::trace::TraceLayer;
    use tracing::instrument::WithSubscriber;

    #[test]
    fn fast_routes_use_matched_labels_and_respect_boundaries() {
        for route in [
            "/health",
            "/ready",
            "/api/v1/public/config",
            "/api/v1/auth/login",
            "/api/v1/users/me",
            "/api/v1/feature-flags",
            "/.well-known/jwks.json",
            "/oauth/userinfo",
        ] {
            assert!(expects_fast_headers(route), "{route}");
        }
        for route in [
            "<unmatched>",
            "/healthcheck",
            "/api/v1/users/me/export",
            "/api/v1/users/me/crash-reports",
            "/api/v1/auth/social/{provider}/callback",
            "/oauth/token",
            "/api/v1/proxy/s/{slug}",
            "/api/v1/llm/gateway/v1/{*path}",
            "/api/v1/public-nyxbot/models/{service_id}/{*path}",
            "/api/v1/assistant/turns",
            "/api/v1/assistant/live",
            "/mcp",
            "/public/mcp",
            "/api/v1/nodes",
            "/api/v1/machines",
        ] {
            assert!(!expects_fast_headers(route), "{route}");
        }
    }

    #[test]
    fn ray_id_requires_one_short_ascii_token() {
        let mut headers = HeaderMap::new();
        assert_eq!(cf_ray(&headers), None);
        for value in ["a", "0123456789abcdef-SIN", &"x".repeat(32)] {
            headers.insert("cf-ray", value.parse().unwrap());
            assert_eq!(cf_ray(&headers).unwrap(), value);
        }
        for value in [
            "",
            "abc def",
            "abc_def",
            "a,b",
            "a/b",
            "\u{e1}",
            &"x".repeat(33),
        ] {
            headers.insert("cf-ray", HeaderValue::from_bytes(value.as_bytes()).unwrap());
            assert_eq!(cf_ray(&headers), None);
        }
        headers.insert("cf-ray", "ray".parse().unwrap());
        headers.append("cf-ray", "other".parse().unwrap());
        assert_eq!(cf_ray(&headers), None);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_headers_warn_only_for_fast_routes_once_per_second() {
        async fn slow() -> StatusCode {
            tokio::time::sleep(Duration::from_millis(20)).await;
            StatusCode::SERVICE_UNAVAILABLE
        }
        static LOG: SlowRequestLog = SlowRequestLog::new(Duration::from_millis(10));
        let app = Router::new()
            .route("/ready", get(|| async { "ready" }))
            .route("/mcp", get(slow))
            .route(
                "/api/v1/public/sse",
                get(|| async {
                    slow().await;
                    ([("content-type", "text/event-stream")], "data")
                }),
            )
            .route(
                "/api/v1/public/stream",
                get(|| async {
                    slow().await;
                    Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>())
                }),
            )
            .route("/api/v1/public/config", get(slow))
            .route("/api/v1/auth/login-code/{id}", get(slow));
        let app =
            crate::mw::request_metrics::with_request_trace(app, None).layer(middleware::from_fn(
                |req, next: middleware::Next| LOG.observe(req, |req| next.run(req)),
            ));
        let logs = capture_warnings(async {
            let upgrade = Request::get("/api/v1/public/config")
                .header("upgrade", "websocket")
                .body(Body::empty())
                .unwrap();
            app.clone().oneshot(upgrade).await.unwrap();
            for path in [
                "/ready",
                "/mcp",
                "/api/v1/public/sse",
                "/api/v1/public/stream",
                "/api/v1/public/config",
                "/api/v1/auth/login-code/private",
            ] {
                let request = Request::get(path)
                    .header("cf-ray", "abc-SIN")
                    .body(Body::empty())
                    .unwrap();
                app.clone().oneshot(request).await.unwrap();
            }
            tokio::time::advance(Duration::from_secs(1)).await;
            let request = Request::get("/api/v1/auth/login-code/private?token=private")
                .header("cf-ray", "invalid value")
                .body(Body::empty())
                .unwrap();
            app.oneshot(request).await.unwrap();
        })
        .await;
        let summaries: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("Request was slow"))
            .collect();
        assert_eq!(summaries.len(), 2, "{logs}");
        assert!(summaries[0].ends_with("suppressed=0"), "{logs}");
        assert!(summaries[1].ends_with("suppressed=1"), "{logs}");
        assert!(logs.contains(r#"method=GET route="/api/v1/public/config" status=503 headers_ms=20 cf_ray="abc-SIN""#), "{logs}");
        assert!(
            logs.contains(r#"route="/api/v1/auth/login-code/{id}""#),
            "{logs}"
        );
        assert_eq!(logs.matches("cf_ray=").count(), 1, "{logs}");
        assert!(!logs.contains("private"), "{logs}");
    }

    #[tokio::test(start_paused = true)]
    async fn proxy_admission_excludes_auth_and_counts_nested_phases_once() {
        let measured = super::proxy_phases(async {
            for (phase, ms) in [
                (Phase::Authentication, 14),
                (Phase::ConnectionResolution, 3),
                (Phase::ConnectionResolution, 4),
                (Phase::CredentialLoad, 2),
                (Phase::ExecutionPermission, 6),
                (Phase::AssistantAdmission, 5),
                (Phase::BillingAdmission, 8),
                (Phase::FundingTransaction, 3),
                (Phase::AssistantRevalidation, 9),
            ] {
                let _timer = PhaseTimer::start(phase);
                tokio::time::advance(Duration::from_millis(ms)).await;
            }
            super::ProxyTimings::snapshot(36)
        })
        .await;
        assert_eq!(measured.authentication_ms, 14);
        assert_eq!(measured.connection_resolution_ms, 7);
        assert_eq!(measured.credential_load_ms, 2);
        assert_eq!(measured.funding_transaction_ms, 3);
        assert_eq!(measured.admission_other_ms, 1);
        assert_eq!(super::ProxyTimings::snapshot(36).admission_other_ms, 36);
    }

    #[tokio::test(start_paused = true)]
    async fn summary_includes_fast_phases_and_entry_time() {
        static LOG: SlowRequestLog = SlowRequestLog::new(Duration::from_secs(1));
        let app = Router::new()
            .route(
                "/api/v1/public/config",
                get(|| async {
                    for (phase, ms) in [
                        (Phase::PerIp, 5),
                        (Phase::PerIp, 7),
                        (Phase::Global, 0),
                        (Phase::FlagRead, 24),
                    ] {
                        let timer = PhaseTimer::start(phase);
                        tokio::time::advance(Duration::from_millis(ms)).await;
                        timer.finish();
                    }
                    tokio::time::advance(Duration::from_millis(964)).await;
                    "ok"
                }),
            )
            .layer(middleware::from_fn(|req, next: middleware::Next| {
                LOG.observe(req, |req| next.run(req))
            }));
        let unix_ms = || {
            super::SystemTime::now()
                .duration_since(super::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        };
        let before = unix_ms();
        let logs = capture_warnings(async {
            let request = Request::get("/api/v1/public/config")
                .body(Body::empty())
                .unwrap();
            app.oneshot(request).await.unwrap();
        })
        .await;
        let after = unix_ms();
        let start: u128 = logs
            .split_once("start_unix_ms=")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!((before..=after).contains(&start), "{logs}");
        assert_eq!(logs.lines().count(), 1, "{logs}");
        assert!(
            logs.contains(r#"status=200 headers_ms=1000 outcome="completed""#),
            "{logs}"
        );
        assert!(
            logs.contains(
                "rate_limit_per_ip_ms=12 rate_limit_global_ms=0 flag_read_ms=24 suppressed=0"
            ),
            "{logs}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_warns_only_at_threshold_and_includes_the_pending_phase() {
        static LOG: SlowRequestLog = SlowRequestLog::new(Duration::from_secs(1));
        let app = Router::new()
            .route(
                "/api/v1/public/config",
                get(|| async {
                    let _timer = PhaseTimer::start(Phase::PerIp);
                    std::future::pending::<StatusCode>().await
                }),
            )
            .layer(middleware::from_fn(|req, next: middleware::Next| {
                LOG.observe(req, |req| next.run(req))
            }));
        let logs = capture_warnings(async {
            for ms in [999, 1000] {
                let request = Request::get("/api/v1/public/config")
                    .body(Body::empty())
                    .unwrap();
                let mut response = std::pin::pin!(app.clone().oneshot(request));
                assert!(futures::poll!(&mut response).is_pending());
                tokio::time::advance(Duration::from_millis(ms)).await;
            }
        })
        .await;
        assert_eq!(logs.lines().count(), 1, "{logs}");
        assert!(
            logs.contains(r#"headers_ms=1000 outcome="cancelled" start_unix_ms="#),
            "{logs}"
        );
        assert!(
            logs.contains("rate_limit_per_ip_ms=1000 suppressed=0"),
            "{logs}"
        );
        assert!(!logs.contains("status="), "{logs}");
        assert!(!logs.contains("rate_limit_global_ms="), "{logs}");
        assert!(!logs.contains("flag_read_ms="), "{logs}");
    }

    #[test]
    fn bounded_service_decoding_preserves_trace_labels() {
        let encoded_limit = "%61".repeat(super::MAX_SERVICE_BYTES);
        for segment in [
            "plain",
            "%61%62",
            "%E4%B8%AD",
            "%FF",
            "trailing%",
            "bad%GG",
            "%%61",
            &encoded_limit,
        ] {
            assert_eq!(
                super::decode_service(segment, &mut [0; super::MAX_SERVICE_BYTES]),
                urlencoding::decode(segment).ok().as_deref(),
            );
        }
        assert!(
            super::decode_service(&(encoded_limit + "b"), &mut [0; super::MAX_SERVICE_BYTES])
                .is_none()
        );
    }

    #[tokio::test]
    async fn http_logs_record_route_labels() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let (oauth, api) = crate::routes::build_router_with_state(state.clone());
        let app = oauth
            .merge(api)
            .with_state(state)
            .layer(TraceLayer::new_for_http().make_span_with(super::span::<Body>));
        let marker = "synthetic-route-value";
        let templates = [
            "/api/v1/connect-links/preview",
            "/api/v1/connect-links/complete",
            "/api/v1/connect-links/cancel",
            "/api/v1/channel-connect-links/preview",
            "/api/v1/channel-connect-links/complete",
            "/api/v1/channel-connect-links/decline",
            "/api/v1/channel-connect-links/retry",
            "/api/v1/channel-connect-links/managed/start",
            "/api/v1/channel-connect-links/managed/complete",
            "/api/v1/channel-connect-links/telegram/start",
            "/api/v1/auth/login-code/redeem",
            "/api/v1/auth/login-code/{id}",
            "/api/v1/devices/code/request",
            "/api/v1/devices/code/poll",
            "/api/v1/devices/code/approve",
            "/api/v1/auth/device/preview",
            "/api/v1/orgs/join/{nonce}",
            "/api/v1/users/me/oauth-consent-requests/{handle}",
            "/nodes/{node_id}/credentials/pending/{pending_id}/accept",
            "/nodes/credentials/pending/{pending_id}/fan-out/accept",
            "/credential-accept/assets/{*file}",
            "/api/v1/webhooks/triggers/{trigger_id}",
            "/api/v1/webhooks/channel/{platform}/{bot_id}",
            "/api/v1/webhooks/channel/telegram-new/manager/{id}",
            "/api/v1/webhooks/call-adapters/{id}",
            "/api/v1/webhooks/call-adapters/{id}/socket/{sid}",
            "/api/v1/webhooks/call-adapters/{id}/sms-receipts/{send}",
            "/oauth/authorize",
            "/health",
            "<unmatched>",
        ];
        let slug = "synthetic-service";
        let id = "03e802a8-73f0-4c24-b1ed-08bcd1f94963";
        let service_routes = [
            ("/api/v1/proxy/s/{slug}", slug),
            ("/api/v1/proxy/s/{slug}/", slug),
            ("/api/v1/proxy/s/{slug}/{*path}", slug),
            ("/api/v1/proxy/{service_id}", id),
            ("/api/v1/proxy/{service_id}/", id),
            ("/api/v1/proxy/{service_id}/{*path}", id),
            ("/api/v1/proxy/services/{service_id}/docs", id),
            ("/api/v1/proxy/nyxbot-voice/{service_id}/{*path}", id),
            ("/api/v1/public-nyxbot/models/{service_id}/{*path}", id),
            ("/api/v1/llm/{provider_slug}/v1/{*path}", slug),
            ("/public/s/{slug}", slug),
            ("/public/s/{slug}/", slug),
            ("/public/s/{slug}/{*path}", slug),
        ];
        let mut cases: Vec<_> = templates
            .into_iter()
            .map(|template| {
                let path = if template == "<unmatched>" {
                    format!("/unknown/{marker}")
                } else {
                    template
                        .split('/')
                        .map(|part| if part.starts_with('{') { marker } else { part })
                        .collect::<Vec<_>>()
                        .join("/")
                };
                (template, path, None)
            })
            .collect();
        for (template, service) in service_routes {
            let path = template
                .replace("{slug}", service)
                .replace("{service_id}", service)
                .replace("{provider_slug}", service)
                .replace("{*path}", &format!("mcp/{marker}"));
            cases.push((template, path, Some(service)));
        }
        cases.extend([
            (
                "/api/v1/llm/gateway/v1/{*path}",
                format!("/api/v1/llm/gateway/v1/{marker}"),
                None,
            ),
            ("/mcp", "/mcp".into(), None),
            ("/public/mcp", "/public/mcp".into(), None),
            (
                "/api/v1/permission-execution/mcp",
                "/api/v1/permission-execution/mcp".into(),
                None,
            ),
            (
                "/api/v1/proxy/s/{slug}/{*path}",
                format!("/api/v1/proxy/s/synthetic%2Dservice/{marker}"),
                Some(slug),
            ),
            (
                "/api/v1/proxy/s/{slug}/{*path}",
                format!("/api/v1/proxy/s/bad%2F{marker}/mcp"),
                None,
            ),
            (
                "/api/v1/proxy/{service_id}/{*path}",
                format!("/api/v1/proxy/{marker}/mcp"),
                None,
            ),
        ]);
        for (template, path, service) in cases {
            let captured = tempfile::NamedTempFile::new().unwrap();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .with_span_events(tracing_subscriber::fmt::format::FmtSpan::NEW)
                .with_writer(captured.reopen().unwrap())
                .finish();
            // Exercise the registered routes without valid transport or authentication context.
            let request = Request::builder()
                .method("TRACE")
                .uri(format!("{path}?ticket={marker}"))
                .header("authorization", format!("Bearer {marker}"))
                .body(Body::empty())
                .unwrap();
            let response = app
                .clone()
                .oneshot(request)
                .with_subscriber(subscriber)
                .await
                .unwrap();
            assert!(
                response.status().is_client_error() || response.status().is_server_error(),
                "{template}"
            );
            let logs = std::fs::read_to_string(captured.path()).unwrap();
            assert!(
                logs.contains("http_request") && logs.contains("method=TRACE"),
                "{template}"
            );
            assert!(
                logs.contains(&format!("path={template}")),
                "{template}: {logs}"
            );
            if let Some(service) = service {
                assert!(
                    logs.contains(&format!(r#"service="{service}""#)),
                    "{template}: {logs}"
                );
            } else {
                assert!(!logs.contains(" service="), "{template}: {logs}");
            }
            assert!(!logs.contains(marker), "{template}");
        }
    }
}

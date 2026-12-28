use super::*;
use crate::handlers::body_limit::{read_body, read_request_body};
use axum::{Router, http::StatusCode, routing::post};
use futures::{FutureExt, stream};
use http_body_util::BodyExt;
use tower::ServiceExt;

const ROUTE: &str = "/public/s/{slug}/{*path}";
const LABELS: &str = r#"route="/public/s/{slug}/{*path}",service="demo""#;

fn app(handler: axum::routing::MethodRouter, metrics: &Arc<Requests>) -> Router {
    with_request_trace(Router::new().route(ROUTE, handler), Some(metrics.clone()))
}

fn request(body: Body) -> Request {
    Request::post("/public/s/de%6Do/private/path?key=private")
        .body(body)
        .unwrap()
}

fn sample(metrics: &Requests, name: &str) -> u64 {
    let mut text = String::new();
    metrics.render(&mut text);
    let prefix = format!("nyxid_http_{name}{{{LABELS}}} ");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing {prefix}"))
        .parse()
        .unwrap()
}

#[tokio::test]
async fn normal_response_releases_on_final_frame_and_counts_each_body_once() {
    let metrics = Arc::new(Requests::default());
    let app = app(
        post(|request: Request| async {
            read_request_body(request, 1 << 20, "test").await.unwrap();
            "response"
        }),
        &metrics,
    );
    for (size, total, large) in [(3, 1, 0), (1 << 20, 2, 1)] {
        let mut body = app
            .clone()
            .oneshot(request(Body::from(vec![0; size])))
            .await
            .unwrap()
            .into_body();
        assert_eq!(body.size_hint().exact(), Some(8));
        assert_eq!(sample(&metrics, "requests_in_flight"), 1);
        assert_eq!(sample(&metrics, "requests_total"), total);
        assert_eq!(
            sample(&metrics, "request_body_bytes_in_flight"),
            size as u64
        );
        assert_eq!(
            sample(&metrics, "request_body_bytes_total"),
            3 + large * (1 << 20)
        );
        assert_eq!(sample(&metrics, "large_request_bodies_total"), large);
        assert_eq!(
            body.frame().await.unwrap().unwrap().into_data().unwrap(),
            "response"
        );
        assert_eq!(sample(&metrics, "requests_in_flight"), 0);
        assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 0);
    }
}

#[tokio::test]
async fn open_response_streams_hold_their_bytes_until_eof_or_drop() {
    let metrics = Arc::new(Requests::default());
    let app = app(
        post(|request: Request| async {
            let (_, body) = request.into_parts();
            read_body(body, 32, "split body").await.unwrap();
            Body::from_stream(stream::iter([
                Ok::<_, Infallible>(Bytes::from_static(b"first")),
                Ok(Bytes::from_static(b"last")),
            ]))
        }),
        &metrics,
    );
    let mut first = app
        .clone()
        .oneshot(request("one".into()))
        .await
        .unwrap()
        .into_body();
    let mut second = app
        .oneshot(request("second".into()))
        .await
        .unwrap()
        .into_body();
    assert_eq!(sample(&metrics, "requests_in_flight"), 2);
    assert_eq!(sample(&metrics, "responses_total"), 2);
    assert_eq!(sample(&metrics, "response_header_seconds_count"), 2);
    let header_time = sample(&metrics, "response_header_microseconds_total");
    assert!(first.frame().await.unwrap().is_ok());
    assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 9);
    drop(first);
    assert_eq!(sample(&metrics, "requests_in_flight"), 1);
    assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 6);
    assert!(second.frame().await.unwrap().is_ok());
    assert!(second.frame().await.unwrap().is_ok());
    assert!(second.frame().await.is_none());
    assert_eq!(sample(&metrics, "responses_total"), 2);
    assert_eq!(
        sample(&metrics, "response_header_microseconds_total"),
        header_time
    );
    assert_eq!(sample(&metrics, "requests_in_flight"), 0);
    assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 0);
}

#[tokio::test]
async fn cancellation_during_upload_releases_visible_partial_bytes() {
    let metrics = Arc::new(Requests::default());
    let app = app(
        post(|request: Request| async {
            read_request_body(request, 2 << 20, "test").await.unwrap();
        }),
        &metrics,
    );
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(2);
    tx.try_send(Ok(vec![0; (1 << 20) - 1].into())).unwrap();
    let mut call = Box::pin(app.oneshot(request(Body::from_stream(
        tokio_stream::wrappers::ReceiverStream::new(rx),
    ))));
    assert!(call.as_mut().now_or_never().is_none());
    assert_eq!(
        sample(&metrics, "request_body_bytes_in_flight"),
        (1 << 20) - 1
    );
    assert_eq!(sample(&metrics, "large_request_bodies_total"), 0);
    tx.try_send(Ok(Bytes::from_static(b"x"))).unwrap();
    tx.try_send(Ok(Bytes::from_static(b"y"))).unwrap();
    assert!(call.as_mut().now_or_never().is_none());
    assert_eq!(
        sample(&metrics, "request_body_bytes_in_flight"),
        (1 << 20) + 1
    );
    assert_eq!(sample(&metrics, "large_request_bodies_total"), 1);
    drop(call);
    assert_eq!(sample(&metrics, "responses_total"), 0);
    assert_eq!(sample(&metrics, "response_header_seconds_count"), 0);
    assert_eq!(sample(&metrics, "response_header_microseconds_total"), 0);
    assert_eq!(sample(&metrics, "requests_in_flight"), 0);
    assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 0);
    assert_eq!(sample(&metrics, "request_body_bytes_total"), (1 << 20) + 1);
}

#[tokio::test]
async fn handler_panic_and_body_limit_error_release_the_guard() {
    let metrics = Arc::new(Requests::default());
    async fn panics(request: Request) {
        read_request_body(request, 8, "panic").await.unwrap();
        panic!("handler panic")
    }
    let fail = app(post(panics), &metrics);
    assert!(
        tokio::spawn(fail.oneshot(request("read".into())))
            .await
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(sample(&metrics, "requests_in_flight"), 0);
    assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 0);

    let limited = app(
        post(|request: Request| async { read_request_body(request, 4, "test").await }),
        &metrics,
    );
    let response = limited.oneshot(request("oversized".into())).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(sample(&metrics, "responses_total"), 1);
    assert_eq!(sample(&metrics, "server_errors_total"), 0);
    assert_eq!(sample(&metrics, "client_errors_total"), 1);
    assert_eq!(sample(&metrics, "too_many_requests_total"), 0);
    assert_eq!(sample(&metrics, "response_header_seconds_count"), 1);
    assert_eq!(sample(&metrics, "requests_in_flight"), 1);
    assert_eq!(sample(&metrics, "request_body_bytes_total"), 13);
    drop(response);
    assert_eq!(sample(&metrics, "requests_in_flight"), 0);
    assert_eq!(sample(&metrics, "request_body_bytes_in_flight"), 0);
}

#[tokio::test]
async fn header_metrics_classify_empty_responses_and_count_429_within_4xx() {
    let metrics = Arc::new(Requests::default());
    for status in [
        StatusCode::NO_CONTENT,
        StatusCode::FOUND,
        StatusCode::BAD_REQUEST,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::BAD_GATEWAY,
    ] {
        let app = app(
            post(move || async move {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                status
            }),
            &metrics,
        );
        let response = app.oneshot(request(Body::empty())).await.unwrap();
        assert_eq!(response.status(), status);
    }
    assert_eq!(sample(&metrics, "responses_total"), 5);
    assert_eq!(sample(&metrics, "response_header_seconds_count"), 5);
    assert_eq!(sample(&metrics, "client_errors_total"), 2);
    assert_eq!(sample(&metrics, "too_many_requests_total"), 1);
    assert_eq!(sample(&metrics, "server_errors_total"), 1);
    assert!(sample(&metrics, "response_header_microseconds_total") >= 2_000);
}

#[tokio::test]
async fn readiness_failures_log_their_reason_and_only_a_plain_drain_is_info() {
    use axum::routing::get;
    use tracing::instrument::WithSubscriber;

    let state = crate::test_utils::test_app_state_no_db().await;
    let metrics = Arc::new(Requests::default());
    let app = with_request_trace(
        Router::new()
            .route("/ready", get(crate::handlers::health::ready))
            .route("/other", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .with_state(state.clone()),
        Some(metrics.clone()),
    );
    let failure = async |path: &str| {
        let captured = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(captured.reopen().unwrap())
            .finish();
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .with_subscriber(subscriber)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        if path == "/ready" {
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert!(response.into_body().is_end_stream());
        }
        let logs = std::fs::read_to_string(captured.path()).unwrap();
        assert_eq!(logs.lines().count(), 1, "{logs}");
        assert!(
            logs.contains("tower_http::trace::on_failure: response failed"),
            "{logs}"
        );
        logs.trim_start().to_owned()
    };
    let stalled = "Status code: 503 Service Unavailable (database pool is stalled)";
    let draining = "Status code: 503 Service Unavailable (server is draining)";

    state.pools.simulate_saturation(true);
    let logs = failure("/ready").await;
    assert!(logs.starts_with("ERROR "), "{logs}");
    assert!(logs.contains(stalled), "{logs}");

    // The stall stays an error when it has started a drain.
    state.shutdown.begin_drain();
    let logs = failure("/ready").await;
    assert!(logs.starts_with("ERROR "), "{logs}");
    assert!(logs.contains(stalled), "{logs}");

    state.pools.simulate_saturation(false);
    let logs = failure("/ready").await;
    assert!(logs.starts_with("INFO "), "{logs}");
    assert!(logs.contains(draining), "{logs}");

    let logs = failure("/other").await;
    assert!(logs.starts_with("ERROR "), "{logs}");
    assert!(
        logs.contains("classification=Status code: 503 Service Unavailable latency="),
        "{logs}"
    );

    let mut text = String::new();
    metrics.render(&mut text);
    let errors = r#"nyxid_http_server_errors_total{route="/ready",service=""} 3"#;
    assert!(text.lines().any(|line| line == errors), "{text}");
}

#[test]
fn header_histogram_has_inclusive_cumulative_buckets_and_seconds_sum() {
    use std::time::Duration;
    let metrics = Requests::default();
    for micros in [5_000, 5_001, 300_000, 60_000_000, 60_000_001] {
        metrics
            .admit(ROUTE, "demo", &axum::http::Method::GET)
            .response(Duration::from_micros(micros), StatusCode::OK);
    }
    let mut text = String::new();
    metrics.render(&mut text);
    let name = "nyxid_http_response_header_seconds";
    assert!(text.contains(&format!("# TYPE {name} histogram\n")));
    let buckets: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with(&format!("{name}_bucket")))
        .collect();
    let expected = [
        ("0.005", 1),
        ("0.01", 2),
        ("0.025", 2),
        ("0.05", 2),
        ("0.1", 2),
        ("0.2", 2),
        ("0.3", 3),
        ("0.5", 3),
        ("1", 3),
        ("2", 3),
        ("5", 3),
        ("10", 3),
        ("30", 3),
        ("60", 4),
        ("+Inf", 5),
    ];
    assert_eq!(buckets.len(), expected.len());
    for (line, (le, count)) in buckets.into_iter().zip(expected) {
        assert_eq!(
            line,
            format!(r#"{name}_bucket{{{LABELS},le="{le}"}} {count}"#)
        );
    }
    assert!(
        text.lines()
            .any(|line| line == format!("{name}_sum{{{LABELS}}} 120.310002"))
    );
    assert_eq!(sample(&metrics, "response_header_seconds_count"), 5);
    assert_eq!(
        sample(&metrics, "response_header_microseconds_total"),
        120_310_002
    );
}

#[test]
fn renders_escaped_labels_and_describes_all_http_families() {
    let metrics = Requests::default();
    drop(metrics.admit("route\\\"\n", "service\n\"\\", &axum::http::Method::GET));
    let mut text = String::new();
    metrics.render(&mut text);
    for (name, kind, value) in [
        ("requests_in_flight", "gauge", 0),
        ("request_body_bytes_in_flight", "gauge", 0),
        ("request_body_bytes_total", "counter", 0),
        ("large_request_bodies_total", "counter", 0),
        ("requests_total", "counter", 1),
        ("responses_total", "counter", 0),
        ("client_errors_total", "counter", 0),
        ("too_many_requests_total", "counter", 0),
        ("server_errors_total", "counter", 0),
        ("response_header_microseconds_total", "counter", 0),
    ] {
        let name = format!("nyxid_http_{name}");
        assert!(text.lines().any(|line| {
            line.strip_prefix(&format!("# HELP {name} "))
                .is_some_and(|s| !s.is_empty())
        }));
        assert!(
            text.lines()
                .any(|line| line == format!("# TYPE {name} {kind}"))
        );
        assert!(text.lines().any(|line| line
            == format!(r#"{name}{{route="route\\\"\n",service="service\n\"\\"}} {value}"#)));
    }
}

#[test]
fn cap_preserves_known_pairs_and_bounds_both_levels_of_overflow() {
    let metrics = Requests::default();
    for i in 0..2_000 {
        drop(metrics.admit("/proxy", &i.to_string(), &axum::http::Method::GET));
    }
    for i in 0..2_000 {
        drop(metrics.admit(&format!("/route{i}"), "service", &axum::http::Method::GET));
    }
    drop(metrics.admit("/proxy", "0", &axum::http::Method::GET));
    drop(metrics.admit("/proxy", "late", &axum::http::Method::GET));
    let mut text = String::new();
    metrics.render(&mut text);
    let totals: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("nyxid_http_requests_total{"))
        .collect();
    assert_eq!(totals.len(), 1_000);
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("nyxid_http_"))
            .count(),
        27_000
    );
    assert!(totals.contains(&r#"nyxid_http_requests_total{route="/proxy",service="0"} 2"#));
    assert!(totals.contains(&r#"nyxid_http_requests_total{route="/proxy",service="_other"} 1101"#));
    assert!(totals.contains(&r#"nyxid_http_requests_total{route="_other",service="_other"} 1902"#));
}

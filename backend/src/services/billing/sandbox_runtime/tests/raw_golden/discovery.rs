use super::*;
use crate::services::billing::sandbox_runtime::tests::{
    raw_custody::opening_event,
    raw_finance::{allocated_v2, completeness_statement},
};

const EVENTS_PATH: &str = "/api/v1/billing/sandboxes/usage-events";
const COMPLETENESS_PATH: &str = "/api/v1/billing/sandboxes/usage-completeness";

#[tokio::test]
async fn sandbox_producer_routes_reach_handlers_through_production_router() {
    let f = fixture("sandbox_producer_full_router").await;
    let fixture = Configurable::new(&f).await;
    let bearer = fixture
        .sign(
            &f,
            f.producer.id(),
            &format!("{READ_SCOPE} {WRITE_SCOPE}"),
            3600,
        )
        .await;
    let write_only = fixture.sign(&f, f.producer.id(), WRITE_SCOPE, 3600).await;
    let app = crate::app_router::build(fixture.state.clone());

    let capabilities =
        json!({"schema_versions":[1,2],"receipt_version":1,"completeness_version":1});
    let queried = format!("{EVENTS_PATH}?probe=1");
    for path in [EVENTS_PATH, queried.as_str()] {
        let (status, headers, body) =
            request(&app, Some(&bearer), "OPTIONS", path, Vec::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(body, capabilities, "{path}");
    }

    for (credential, status_expected, error) in [
        (None, StatusCode::UNAUTHORIZED, "unauthorized"),
        (
            Some(write_only.as_str()),
            StatusCode::FORBIDDEN,
            "forbidden",
        ),
    ] {
        let (status, _, body) = request(&app, credential, "OPTIONS", EVENTS_PATH, Vec::new()).await;
        assert_eq!(status, status_expected);
        assert_eq!(body, json!({"error":error}));
    }

    let mut disabled = fixture.state.clone();
    disabled.config.sandbox_usage.ingest = false;
    let (status, _, body) = request(
        &crate::app_router::build(disabled),
        Some(&bearer),
        "OPTIONS",
        EVENTS_PATH,
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error":"feature_disabled"}));

    const OTHER_PRIVATE_PATH: &str = "/api/v1/billing/credit-status";
    let origin = &fixture.state.config.frontend_url;
    let trailing_slash = format!("{EVENTS_PATH}/");
    for (path, cors_header) in [
        (EVENTS_PATH, Some((header::ORIGIN, origin.as_str()))),
        (
            EVENTS_PATH,
            Some((header::ACCESS_CONTROL_REQUEST_METHOD, "POST")),
        ),
        (trailing_slash.as_str(), None),
        (OTHER_PRIVATE_PATH, None),
    ] {
        let mut options = Request::builder().method("OPTIONS").uri(path);
        if let Some((name, value)) = cors_header {
            options = options.header(name, value);
        }
        let response = app
            .clone()
            .oneshot(options.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert!(
            to_bytes(response.into_body(), 0).await.unwrap().is_empty(),
            "{path}"
        );
    }

    for (path, method) in [(OTHER_PRIVATE_PATH, "GET"), (EVENTS_PATH, "POST")] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri(path)
                    .header(header::ORIGIN, origin.as_str())
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, method)
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let headers = response.headers();
        assert_eq!(
            headers[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            origin.as_str()
        );
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_CREDENTIALS], "true");
        let methods = headers[header::ACCESS_CONTROL_ALLOW_METHODS]
            .to_str()
            .unwrap();
        assert!(methods.split(',').any(|value| value.trim() == method));
        let allowed_headers = headers[header::ACCESS_CONTROL_ALLOW_HEADERS]
            .to_str()
            .unwrap();
        assert!(
            allowed_headers
                .split(',')
                .any(|value| value.trim() == "authorization")
        );
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }

    let stream_id = Uuid::new_v4().to_string();
    let opening = opening_event(&f.owner, &stream_id);
    let opening_bytes = serde_json::to_vec(&opening).unwrap();
    let opening_digest = digest(&opening_bytes);
    let (status, _, receipt) =
        request(&app, Some(&bearer), "POST", EVENTS_PATH, opening_bytes).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(receipt["receipt"]["event_id"], opening["event_id"]);
    assert_eq!(receipt["receipt"]["payload_digest"], opening_digest);

    let event_id = opening["event_id"].as_str().unwrap();
    let (status, _, received) = request(
        &app,
        Some(&bearer),
        "GET",
        &format!("/api/v1/billing/sandboxes/usage-receipts/{event_id}"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(received, receipt);

    let (status, _, cursor) = request(
        &app,
        Some(&bearer),
        "GET",
        &format!("/api/v1/billing/sandboxes/usage-cursors/{stream_id}"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cursor["stream_id"], stream_id);
    assert_eq!(cursor["contiguous_custody_sequence"], "1");

    // Completeness is accepted independently of its referenced event. The
    // validator waits for that evidence after accepting the immutable bytes.
    let usage = allocated_v2(&f.owner, &stream_id, opening_digest);
    let statement = completeness_statement(&usage, &serde_json::to_vec(&usage).unwrap());
    let statement_bytes = serde_json::to_vec(&statement).unwrap();
    let statement_digest = digest(&statement_bytes);
    let (status, _, receipt) = request(
        &app,
        Some(&bearer),
        "POST",
        COMPLETENESS_PATH,
        statement_bytes,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        receipt["receipt"]["statement_id"],
        statement["statement_id"]
    );
    assert_eq!(receipt["receipt"]["statement_digest"], statement_digest);
    assert_eq!(receipt["validation"]["status"], "pending");

    let statement_id = statement["statement_id"].as_str().unwrap();
    let (status, _, received) = request(
        &app,
        Some(&bearer),
        "GET",
        &format!("{COMPLETENESS_PATH}/{statement_id}"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(received, receipt);

    fixture.state.shutdown.stop();
    let stopped = app
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri(EVENTS_PATH)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stopped.status(), StatusCode::SERVICE_UNAVAILABLE);
    f.db.drop().await.unwrap();
}

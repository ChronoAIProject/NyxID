use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    AppState,
    config::AdminMfaEnforcement,
    crypto::jwt,
    models::user::{COLLECTION_NAME, User, UserType},
    services::{analytics_consent_service as consent, job_health, role_service, token_service},
    telemetry::TelemetryClient,
    test_utils::{
        TEST_WAIT_TIMEOUT, await_responsive_majority_io, connect_transaction_test_database,
        test_app_state, test_user, with_manual_clock,
    },
};

const PREFERENCE: &str = "/api/v1/users/me/preferences/analytics";
const PAGEVIEWS: &str = "/api/v1/users/me/preferences/analytics/web-pageviews";
const EVENTS: &str = "/api/v1/users/me/analytics/events";
const COHORTS: &str = "/api/v1/admin/usage/cohorts";

async fn fixture(name: &str) -> (AppState, String, String) {
    let db = connect_transaction_test_database(name).await;
    let owner = Uuid::new_v4().to_string();
    db.collection::<User>(COLLECTION_NAME)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let state = test_app_state(db);
    let session = token_service::create_browser_session(
        &state.db, &owner, None, None, None, false, None, false,
    )
    .await
    .unwrap();
    let cookie = format!("nyx_session={}", session.session_token);
    (state, owner, cookie)
}

fn router(state: &AppState) -> Router {
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    public
        .merge(private)
        .layer(axum::middleware::from_fn(
            crate::mw::telemetry::telemetry_mw,
        ))
        .with_state(state.clone())
}

fn request(method: Method, path: &str, owner: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::ORIGIN, "http://localhost:3000")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-nyxid-client", "ui")
        .header("x-nyxid-analytics", "enabled")
        .header("x-nyxid-analytics-account", owner)
}

async fn send(app: &Router, request: axum::http::request::Builder, body: Value) -> Response {
    app.clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

async fn private_json(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn bearer(state: &AppState, owner: &str) -> String {
    let token = jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(owner).unwrap(),
        "openid account:read account:write",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    format!("Bearer {token}")
}

fn stage(state: &AppState, stage: &str) -> u64 {
    let prefix =
        format!("nyxid_analytics_pipeline_total{{stream=\"pageview\",stage=\"{stage}\"}} ");
    job_health::metrics::render(&state.jobs, false)
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn pageview_choice_requires_browser_authority_usage_permission_and_matching_revision() {
    let (state, owner, cookie) = fixture("pageview_choice_route").await;
    let app = router(&state);
    let put = || request(Method::PUT, PAGEVIEWS, &owner).header(header::COOKIE, &cookie);
    let choice = |account_id: &str, expected_revision: Option<&str>| json!({"account_id": account_id, "enabled": true, "expected_revision": expected_revision});
    assert_eq!(
        send(&app, put(), choice(&Uuid::new_v4().to_string(), None))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            request(Method::PUT, PAGEVIEWS, &owner)
                .header(header::AUTHORIZATION, bearer(&state, &owner)),
            choice(&owner, None)
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, put(), choice(&owner, Some("not-a-revision")))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, put(), choice(&owner, None)).await.status(),
        StatusCode::CONFLICT
    );
    assert!(
        consent::read_preferences(&state.db, &owner)
            .await
            .unwrap()
            .web_pageviews
            .is_none()
    );

    let usage = consent::set(&state.db, &owner, true).await.unwrap();
    let saved = private_json(send(&app, put(), choice(&owner, None)).await).await;
    assert_eq!(saved["account_id"], owner);
    assert_eq!(saved["enabled"], true);
    assert_eq!(
        send(&app, put(), choice(&owner, None)).await.status(),
        StatusCode::CONFLICT
    );
    let stale = Uuid::new_v4().to_string();
    assert_eq!(
        send(&app, put(), choice(&owner, Some(&stale)))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let preferences = consent::read_preferences(&state.db, &owner).await.unwrap();
    assert_eq!(preferences.analytics, usage);
    assert_eq!(
        saved["revision"],
        preferences.web_pageviews.unwrap().revision
    );
}

#[tokio::test]
async fn pageview_relay_delivers_only_current_cookie_offer_with_device_permission() {
    let (mut state, owner, cookie) = fixture("pageview_relay_route").await;
    let usage = consent::set(&state.db, &owner, true).await.unwrap();
    let chosen = consent::set_web_pageviews(&state.db, &owner, true, None)
        .await
        .unwrap();
    let (tx, mut captures) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let receiver = Router::new().route(
        "/capture/",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let tx = tx.clone();
            async move {
                tx.send(body).unwrap();
                StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state.config.telemetry_host = Some(format!("http://{}", listener.local_addr().unwrap()));
    state.config.telemetry_dsn = Some("fixture-only".into());
    let server = tokio::spawn(async move { axum::serve(listener, receiver).await.unwrap() });
    state.telemetry = TelemetryClient::from_config(
        &state.config,
        Some(state.db.clone()),
        state.jobs.analytics.clone(),
    );
    let app = router(&state);
    let get = || request(Method::GET, PREFERENCE, &owner).header(header::COOKIE, &cookie);
    let post = || request(Method::POST, EVENTS, &owner).header(header::COOKIE, &cookie);

    let token_read = private_json(
        send(
            &app,
            request(Method::GET, PREFERENCE, &owner)
                .header(header::AUTHORIZATION, bearer(&state, &owner)),
            Value::Null,
        )
        .await,
    )
    .await;
    assert!(token_read.get("web_pageviews").is_none());
    assert!(token_read.get("web_pageview_session").is_none());
    let unmarked = private_json(send(&app, get(), Value::Null).await).await;
    assert_eq!(unmarked["web_pageviews"]["revision"], chosen.revision);
    assert_eq!(stage(&state, "eligible_preference"), 1);
    assert_eq!(stage(&state, "offer"), 0);
    let offered =
        private_json(send(&app, get().header("x-nyxid-web-pageview", "1"), Value::Null).await)
            .await;
    let proof = offered["web_pageview_session"]["token"].as_str().unwrap();
    assert_eq!(stage(&state, "offer"), 1);

    let event = |session: &str| {
        json!({
            "account_id": owner, "revision": usage.revision,
            "event": {"name": "web.page_view", "props": {"route": "assistant",
                "session": session, "pageview_revision": chosen.revision}}
        })
    };
    for (header, value) in [
        ("dnt", "1"),
        ("sec-gpc", "1"),
        ("x-nyxid-analytics", "disabled"),
    ] {
        let mut request = get().body(Body::empty()).unwrap();
        request.headers_mut().insert(header, value.parse().unwrap());
        let denied = private_json(app.clone().oneshot(request).await.unwrap()).await;
        assert!(denied.get("web_pageview_session").is_none());
        let mut request = post().body(Body::from(event(proof).to_string())).unwrap();
        request.headers_mut().insert(header, value.parse().unwrap());
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    let (session, signature) = proof.split_once('.').unwrap();
    let bogus = format!(
        "{session}.{}{}",
        if signature.starts_with('0') { "1" } else { "0" },
        &signature[1..]
    );
    assert_eq!(
        send(&app, post(), event(&bogus)).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(stage(&state, "rejected"), 4);
    assert_eq!(stage(&state, "queued"), 0);

    let mut unavailable = state.clone();
    unavailable.telemetry = None;
    assert_eq!(
        send(&router(&unavailable), post(), event(proof))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(stage(&state, "admission_dropped"), 1);
    let mut invalid_origin = state.clone();
    invalid_origin.config.frontend_url.push_str("/private");
    assert_eq!(
        send(&router(&invalid_origin), post(), event(proof))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(stage(&state, "rejected"), 5);
    assert_eq!(stage(&state, "queued"), 0);

    // The server still enforces its linearizable read limit. Hold Tokio time
    // through the worker's consent check and dispatch transaction, since a
    // timeout there drops an already queued job without sending a capture.
    await_responsive_majority_io(&state.db).await;
    let delivery = with_manual_clock(async {
        loop {
            assert_eq!(
                send(&app, post(), event(proof)).await.status(),
                StatusCode::NO_CONTENT
            );
            if stage(&state, "queued") != 0 {
                break;
            }
            // Only an admission drop can be retried. Never submit a second job.
            futures_timer::Delay::new(Duration::from_millis(200)).await;
        }
        assert_eq!(stage(&state, "queued"), 1);
        captures.recv().await.expect("capture server closed")
    });
    let delivered = tokio::select! {
        body = delivery => body,
        () = futures_timer::Delay::new(TEST_WAIT_TIMEOUT) => panic!(
            "pageview not delivered: queued={}, dispatch_dropped={}",
            stage(&state, "queued"), stage(&state, "dispatch_dropped")
        ),
    };
    assert_eq!(delivered["event"], "$pageview");
    assert_eq!(delivered["distinct_id"], owner);
    assert_eq!(delivered["properties"]["$pathname"], "/assistant");
    assert_eq!(delivered["properties"]["$session_id"], session);
    consent::set(&state.db, &owner, false).await.unwrap();
    let disabled = private_json(send(&app, get(), Value::Null).await).await;
    assert!(disabled.get("web_pageview_session").is_none());
    assert_eq!(disabled["web_pageviews"]["enabled"], true);
    assert_eq!(
        send(&app, post(), event(proof)).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(stage(&state, "queued"), 1);
    server.abort();
}

#[tokio::test]
async fn cohort_route_checks_access_rejects_filters_and_returns_private_cells() {
    use crate::services::admin_usage_service::cohorts::{COHORT_TESTS, occupy_report_slot};
    let (mut state, owner, cookie) = fixture("cohort_route").await;
    state.config.admin_mfa_enforcement = AdminMfaEnforcement::Off;
    role_service::seed_system_roles(&state.db).await.unwrap();
    let app = router(&state);
    let get = |path| request(Method::GET, path, &owner).header(header::COOKIE, &cookie);
    assert_eq!(
        send(&app, request(Method::GET, COHORTS, &owner), Value::Null)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, get(COHORTS), Value::Null).await.status(),
        StatusCode::FORBIDDEN
    );

    let roles = role_service::get_platform_role_ids(&state.db)
        .await
        .unwrap();
    use mongodb::bson::{Document, doc};
    state
        .db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id": &owner},
            doc! {"$set":{"role_ids":[roles.admin]}},
        )
        .await
        .unwrap();
    let filter = format!("{COHORTS}?owner_id={owner}");
    assert_eq!(
        send(&app, get(&filter), Value::Null).await.status(),
        StatusCode::BAD_REQUEST
    );
    let _serial = COHORT_TESTS.lock().await;
    {
        let _busy = occupy_report_slot();
        let response = send(&app, get(COHORTS), Value::Null).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
    }
    let result = private_json(send(&app, get(COHORTS), Value::Null).await).await;
    assert_eq!(result["minimum_cell_size"], 10);
    assert_eq!(result["cells"], json!([]));
    assert!(result.get("cohort_start").is_some() && result.get("cohort_end").is_some());
    assert_eq!(result.as_object().unwrap().len(), 4);
}

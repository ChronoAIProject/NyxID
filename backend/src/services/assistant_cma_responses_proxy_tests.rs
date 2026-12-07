use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::Request;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const CUTOFF_MARKER: &str = "cma-legacy-sandboxes-v1";
const CUTOFF_COLLECTION: &str = "assistant_migrations";

#[derive(Default)]
struct ResponsesV2DoubleState {
    commands: HashMap<(String, String), (String, String)>,
    admitted: usize,
    stream_required_rejections: usize,
}

#[derive(Clone, Default)]
struct ResponsesV2Double {
    state: Arc<Mutex<ResponsesV2DoubleState>>,
}

impl wiremock::Respond for ResponsesV2Double {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let parsed: Value = match serde_json::from_slice(&request.body) {
            Ok(value) => value,
            Err(_) => {
                return ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "error": {
                        "type": "invalid_request_error",
                        "code": "invalid_json",
                        "message": "A JSON response request is required.",
                        "param": "body"
                    }
                }));
            }
        };
        if parsed.get("stream") != Some(&Value::Bool(true)) {
            self.state.lock().unwrap().stream_required_rejections += 1;
            return ResponseTemplate::new(422).set_body_json(serde_json::json!({
                "error": {
                    "type": "invalid_request_error",
                    "code": "stream_required",
                    "message": "Response creation requires stream: true.",
                    "param": "stream"
                }
            }));
        }
        let key = request
            .headers
            .get("idempotency-key")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let route = request.url.path().to_owned();
        let digest = wire_hash(&request.body);
        let mut state = self.state.lock().unwrap();
        if let Some((previous_digest, sse_body)) = state.commands.get(&(route.clone(), key.clone()))
        {
            if previous_digest == &digest {
                return ResponseTemplate::new(200)
                    .set_body_raw(sse_body.clone(), "text/event-stream");
            }
            return ResponseTemplate::new(409).set_body_json(serde_json::json!({
                "error": {
                    "type": "invalid_request_error",
                    "code": "agent_command_key_conflict",
                    "message": "This Idempotency-Key already names a different command.",
                    "param": "Idempotency-Key"
                }
            }));
        }
        state.admitted += 1;
        let response_id = format!("resp_{}", state.admitted);
        let agent_id = parsed
            .get("conversation")
            .and_then(|value| value.as_str().or_else(|| value.get("id")?.as_str()))
            .or_else(|| {
                route
                    .strip_prefix("/api/v2/agents/")
                    .and_then(|rest| rest.strip_suffix("/responses"))
            })
            .unwrap_or("agt_tracked");
        let sse = format!(
            "event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"{response_id}\",\"object\":\"response\",\"status\":\"queued\",\"conversation\":{{\"id\":\"{agent_id}\"}}}}}}\n\nevent: response.output_text.delta\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"OK.\"}}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"{response_id}\",\"object\":\"response\",\"status\":\"completed\",\"conversation\":{{\"id\":\"{agent_id}\"}}}}}}\n\n"
        );
        state.commands.insert((route, key), (digest, sse.clone()));
        ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
    }
}

struct ProxyFixture {
    base: Fixture,
    state: crate::AppState,
    auth: crate::mw::auth::AuthUser,
}

impl ProxyFixture {
    async fn new() -> Self {
        let base = Fixture::new().await;
        base.db
            .collection::<bson::Document>(CUTOFF_COLLECTION)
            .insert_one(doc! {
                "_id": CUTOFF_MARKER,
                "cutoff": bson::DateTime::parse_rfc3339_str("2026-01-02T00:00:00Z").unwrap(),
                "rule": "earliest_creation",
            })
            .await
            .unwrap();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let endpoint = crate::test_utils::test_user_endpoint(
            &endpoint_id,
            &base.owner,
            "CMA",
            &base.server.uri(),
            None,
            Some(&base.catalog.id),
        );
        base.db
            .collection::<crate::models::user_endpoint::UserEndpoint>(
                crate::models::user_endpoint::COLLECTION_NAME,
            )
            .insert_one(&endpoint)
            .await
            .unwrap();
        let mut user_service = crate::test_utils::test_user_service(
            &user_service_id,
            &base.owner,
            "cma",
            &endpoint_id,
            Some(&base.catalog.id),
            None,
        );
        user_service.identity_propagation_mode = "jwt".into();
        user_service.source = Some(crate::models::user_service::AUTO_PROVISION_SOURCE.into());
        base.db
            .collection::<crate::models::user_service::UserService>(
                crate::models::user_service::COLLECTION_NAME,
            )
            .insert_one(&user_service)
            .await
            .unwrap();
        crate::test_utils::set_test_approval_preference(&base.db, &base.owner, false).await;
        let state = crate::test_utils::test_app_state(base.db.clone());
        let mut auth = crate::test_utils::test_auth_user(&base.owner);
        auth.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        auth.api_key_id = Some(uuid::Uuid::new_v4().to_string());
        auth.scope = "proxy".into();
        auth.allow_all_services = false;
        auth.allowed_service_ids = vec![user_service_id];
        Self { base, state, auth }
    }

    async fn insert_tracked_sandbox(&self, remote_id: &str) {
        self.base
            .db
            .collection::<bson::Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": uuid::Uuid::new_v4().to_string(),
                "user_id": &self.base.owner,
                "cma_service_id": &self.base.catalog.id,
                "cma_sandbox_id": remote_id,
                "label": "Tracked Sandbox",
                "source": "nyxbot",
                "creation_ref": uuid::Uuid::new_v4().to_string(),
                "generation": 1_i64,
                "occupies_account_slot": true,
                "admission_state": "associated",
                "observation_state": "ready",
                "created_at": bson::DateTime::parse_rfc3339_str("2026-06-01T00:00:00Z").unwrap(),
                "updated_at": bson::DateTime::now(),
            })
            .await
            .unwrap();
    }

    async fn call(
        &self,
        http_method: &str,
        subpath: &str,
        idempotency_key: Option<&str>,
        body: Option<&[u8]>,
    ) -> AppResult<axum::response::Response> {
        let mut builder = Request::builder()
            .method(http_method)
            .uri(format!("/api/v1/proxy/s/cma{subpath}"))
            .extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy,
                ),
            );
        if let Some(key) = idempotency_key {
            builder = builder.header("Idempotency-Key", key);
        }
        let body = match body {
            Some(bytes) => {
                builder = builder.header("Content-Type", "application/json");
                Body::from(bytes.to_vec())
            }
            None => Body::empty(),
        };
        let request = builder.body(body).unwrap();
        let mut resolved_slug = String::new();
        Box::pin(crate::handlers::proxy::proxy_request_by_slug_inner(
            &self.state,
            &self.auth,
            "cma",
            subpath.trim_start_matches('/'),
            request,
            &mut resolved_slug,
        ))
        .await
    }

    async fn drop_db(self) {
        self.base.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_proxy_responses_v2_streaming_tracked_sandbox_preserves_wire_and_idempotency() {
    let f = ProxyFixture::new().await;
    f.insert_tracked_sandbox("sbx_tracked").await;
    let double = ResponsesV2Double::default();
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_tracked",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-06-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_tracked",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_tracked",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/responses/resp_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "resp_1",
            "object": "response",
            "status": "completed",
            "conversation": {"id": "agt_tracked"}
        })))
        .mount(&f.base.server)
        .await;
    for route in ["/api/v2/responses", "/api/v2/agents/agt_tracked/responses"] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(double.clone())
            .mount(&f.base.server)
            .await;
    }

    let cases = [
        (
            "/api/v2/responses",
            "resp-canonical-key",
            br#"{ "conversation": "agt_tracked", "input": "Reply with OK.", "stream": true }"#
                .as_slice(),
            "resp_1",
        ),
        (
            "/api/v2/agents/agt_tracked/responses",
            "resp-agent-key",
            br#"{ "input": "Reply with OK.", "stream": true }"#.as_slice(),
            "resp_2",
        ),
    ];

    for (index, (route, key, body, expected_resp_id)) in cases.into_iter().enumerate() {
        let first = f
            .call("POST", route, Some(key), Some(body))
            .await
            .expect("tracked streaming Responses v2 creation must be forwarded");
        assert_eq!(first.status(), 200);
        assert!(
            first.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        let first_bytes = axum::body::to_bytes(first.into_body(), 65536)
            .await
            .unwrap();
        let first_text = std::str::from_utf8(&first_bytes).unwrap();
        assert!(first_text.contains("event: response.created"));
        assert!(first_text.contains(expected_resp_id));
        assert!(first_text.contains("event: response.completed"));

        let retry = f
            .call("POST", route, Some(key), Some(body))
            .await
            .expect("exact retry must succeed");
        assert_eq!(retry.status(), 200);
        let retry_bytes = axum::body::to_bytes(retry.into_body(), 65536)
            .await
            .unwrap();
        assert_eq!(retry_bytes, first_bytes);

        assert_eq!(
            double.state.lock().unwrap().admitted,
            index + 1,
            "exact retry must admit only one command on {route}"
        );
        let received = f.base.server.received_requests().await.unwrap();
        let posts: Vec<_> = received
            .iter()
            .filter(|req| req.method == "POST" && req.url.path() == route)
            .collect();
        assert_eq!(posts.len(), 2);
        for post in posts {
            assert_eq!(post.body, body);
            assert_eq!(post.headers["idempotency-key"], key);
        }
    }

    let retrieved = f
        .call("GET", "/api/v2/responses/resp_1", None, None)
        .await
        .expect("retrieval through proxy must succeed");
    assert_eq!(retrieved.status(), 200);
    let retrieved_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(retrieved.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retrieved_json["id"], "resp_1");
    f.drop_db().await;
}

#[tokio::test]
async fn cma_proxy_directly_created_sandbox_readable_but_creation_refused_with_provenance_error() {
    let f = ProxyFixture::new().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_direct",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_direct",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/workspaces/wks_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "wks_direct",
            "sandbox_id": "sbx_direct"
        })))
        .mount(&f.base.server)
        .await;

    // Reads on the directly created Sandbox and Agent succeed through the proxy.
    for read_path in ["/api/v1/sandboxes/sbx_direct", "/api/v1/agents/agt_direct"] {
        let response = f.call("GET", read_path, None, None).await.unwrap();
        assert_eq!(response.status(), 200, "{read_path}");
    }

    for (route, body) in [
        (
            "/api/v2/responses",
            br#"{"conversation":"agt_direct","input":"Reply with OK.","stream":true}"#.as_slice(),
        ),
        (
            "/api/v2/agents/agt_direct/responses",
            br#"{"input":"Reply with OK.","stream":true}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"direct-child","sandbox_id":"sbx_direct"}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"direct-ws-child","workspace_id":"wks_direct"}"#.as_slice(),
        ),
    ] {
        let error = f
            .call("POST", route, Some("direct-key"), Some(body))
            .await
            .unwrap_err();
        assert_eq!(
            error.status_code(),
            axum::http::StatusCode::CONFLICT,
            "{route}"
        );
        let response = error.response_body();
        assert_eq!(response.error, "cma_sandbox_provenance_required", "{route}");
        assert_eq!(response.error_code, 13700, "{route}");
        assert!(
            response
                .message
                .starts_with("Sandbox was not created through NyxID"),
            "{route}: {}",
            response.message
        );
        assert!(
            response
                .message
                .contains("Create the Sandbox through NyxID"),
            "{route}: {}",
            response.message
        );
        let details = response
            .details
            .expect("provenance refusal includes details");
        assert_eq!(details["reason"], "sandbox_not_created_through_nyxid");
        assert!(
            details["hint"]
                .as_str()
                .unwrap()
                .contains("Create the Sandbox through NyxID")
        );
    }

    assert_eq!(f.base.post_count().await, 0);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_proxy_missing_and_foreign_resources_remain_concealed_not_found() {
    let f = ProxyFixture::new().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_forbidden"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_foreign"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_foreign",
            "owner": "other-owner",
            "sandbox_id": "sbx_foreign",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_forbidden"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_foreign"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_foreign",
            "owner": "other-owner",
            "status": "active",
            "created_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_shared"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_shared",
            "owner": &f.base.owner,
            "access": "shared",
            "status": "active",
            "created_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/workspaces/wks_missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.base.server)
        .await;

    for (route, body) in [
        (
            "/api/v2/responses",
            br#"{"conversation":"agt_missing","input":"hi","stream":true}"#.as_slice(),
        ),
        (
            "/api/v2/responses",
            br#"{"conversation":"agt_forbidden","input":"hi","stream":true}"#.as_slice(),
        ),
        (
            "/api/v2/responses",
            br#"{"conversation":"agt_foreign","input":"hi","stream":true}"#.as_slice(),
        ),
        (
            "/api/v2/agents/agt_missing/responses",
            br#"{"input":"hi","stream":true}"#.as_slice(),
        ),
        (
            "/api/v2/agents/agt_forbidden/responses",
            br#"{"input":"hi","stream":true}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"x","sandbox_id":"sbx_missing"}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"x","sandbox_id":"sbx_forbidden"}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"x","sandbox_id":"sbx_foreign"}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"x","sandbox_id":"sbx_shared"}"#.as_slice(),
        ),
        (
            "/api/v1/agents",
            br#"{"name":"x","workspace_id":"wks_missing"}"#.as_slice(),
        ),
    ] {
        let error = f
            .call("POST", route, Some("conceal-key"), Some(body))
            .await
            .unwrap_err();
        assert_eq!(
            error.status_code(),
            axum::http::StatusCode::NOT_FOUND,
            "{route}"
        );
        let response = error.response_body();
        assert_eq!(response.error, "not_found", "{route}");
        assert_eq!(response.error_code, 1003, "{route}");
        assert!(response.details.is_none(), "{route}");
    }

    assert_eq!(f.base.post_count().await, 0);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_proxy_responses_v2_stream_false_forwards_to_cma_422_on_eligible_agent() {
    let f = ProxyFixture::new().await;
    f.insert_tracked_sandbox("sbx_tracked").await;
    let double = ResponsesV2Double::default();
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_tracked",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-06-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_tracked",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_tracked",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_direct",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_direct",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.base.server)
        .await;
    for route in [
        "/api/v2/responses",
        "/api/v2/agents/agt_tracked/responses",
        "/api/v2/agents/agt_direct/responses",
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(double.clone())
            .mount(&f.base.server)
            .await;
    }

    for (route, key, body) in [
        (
            "/api/v2/responses",
            "stream-false-canonical",
            br#"{"conversation":"agt_tracked","input":"Reply with OK.","stream":false}"#.as_slice(),
        ),
        (
            "/api/v2/agents/agt_tracked/responses",
            "stream-false-agent",
            br#"{"input":"Reply with OK.","stream":false}"#.as_slice(),
        ),
    ] {
        let response = f
            .call("POST", route, Some(key), Some(body))
            .await
            .expect("eligible Agent stream:false should forward to CMA");
        assert_eq!(response.status(), 422, "{route}");
        let json: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(json["error"]["code"], "stream_required", "{route}: {json}");
        assert_eq!(json["error"]["param"], "stream", "{route}: {json}");
    }
    assert_eq!(double.state.lock().unwrap().admitted, 0);
    assert_eq!(double.state.lock().unwrap().stream_required_rejections, 2);

    // Ineligible directly-created Sandbox still stops at provenance before forwarding.
    let direct_err = f
        .call(
            "POST",
            "/api/v2/responses",
            Some("stream-false-direct"),
            Some(br#"{"conversation":"agt_direct","input":"Reply with OK.","stream":false}"#),
        )
        .await
        .unwrap_err();
    assert_eq!(direct_err.status_code(), axum::http::StatusCode::CONFLICT);
    assert_eq!(direct_err.error_code(), 13700);

    // Missing Agent stays concealed 404 before forwarding.
    let missing_err = f
        .call(
            "POST",
            "/api/v2/responses",
            Some("stream-false-missing"),
            Some(br#"{"conversation":"agt_missing","input":"Reply with OK.","stream":false}"#),
        )
        .await
        .unwrap_err();
    assert_eq!(missing_err.status_code(), axum::http::StatusCode::NOT_FOUND);
    assert_eq!(missing_err.error_code(), 1003);
    assert_eq!(f.base.post_count().await, 2);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_proxy_account_slot_occupied_409_keeps_pinned_message_and_provides_actionable_details()
{
    for (holding, doc_fields, expected_hint_substring) in [
        (
            "live_sandbox",
            doc! {
                "cma_sandbox_id": "sbx_existing",
                "admission_state": "associated",
                "observation_state": "ready",
                "submission_state": "confirmed",
            },
            "sandbox_id",
        ),
        (
            "retiring",
            doc! {
                "cma_sandbox_id": "sbx_retiring",
                "admission_state": "retiring",
                "observation_state": "ready",
                "submission_state": "confirmed",
                "retire_requested_at": bson::DateTime::now(),
            },
            "retire",
        ),
        (
            "creation_unknown",
            doc! {
                "cma_sandbox_id": bson::Bson::Null,
                "admission_state": "unknown",
                "observation_state": "unknown",
                "submission_state": "unknown",
                "idempotency_key": "earlier-key",
                "request_hash": "earlier-hash",
            },
            "Idempotency-Key",
        ),
        (
            "creation_in_progress",
            doc! {
                "cma_sandbox_id": bson::Bson::Null,
                "admission_state": "reserved",
                "observation_state": "unknown",
                "submission_state": "pending",
                "idempotency_key": "pending-key",
                "request_hash": "pending-hash",
            },
            "Idempotency-Key",
        ),
    ] {
        let f = ProxyFixture::new().await;
        let reservation_id = uuid::Uuid::new_v4().to_string();
        let mut row = doc! {
            "_id": &reservation_id,
            "user_id": &f.base.owner,
            "cma_service_id": &f.base.catalog.id,
            "label": "Held Sandbox",
            "source": "nyxbot",
            "creation_ref": uuid::Uuid::new_v4().to_string(),
            "generation": 1_i64,
            "occupies_account_slot": true,
            "created_at": bson::DateTime::now(),
            "updated_at": bson::DateTime::now(),
        };
        row.extend(doc_fields);
        f.base
            .db
            .collection::<bson::Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
            .insert_one(row)
            .await
            .unwrap();

        let error = f
            .call(
                "POST",
                "/api/v1/agents",
                Some("new-slot-key"),
                Some(br#"{"name":"second-agent"}"#),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.status_code(),
            axum::http::StatusCode::CONFLICT,
            "{holding}"
        );
        let body = error.response_body();
        assert_eq!(body.error, "conflict", "{holding}");
        assert_eq!(body.error_code, 1004, "{holding}");
        assert_eq!(
            body.message, "Conflict: cma_sandbox_account_slot_occupied",
            "{holding}"
        );
        let details = body.details.expect("slot refusal includes details");
        assert_eq!(details["reservation_id"], reservation_id, "{holding}");
        assert_eq!(details["holding"], holding, "{holding}");
        assert_eq!(
            details["reason"], "cma_sandbox_account_slot_occupied",
            "{holding}"
        );
        assert!(
            details["release_condition"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "{holding}"
        );
        let hint = details["hint"]
            .as_str()
            .expect("slot refusal includes hint");
        assert!(
            hint.to_ascii_lowercase()
                .contains(&expected_hint_substring.to_ascii_lowercase()),
            "{holding}: {hint}"
        );
        assert_eq!(f.base.post_count().await, 0, "{holding}");
        f.drop_db().await;
    }
}

#[tokio::test]
async fn cma_proxy_provenance_error_throttle_tool_projection_and_keyless_behavior() {
    assert!(AppError::CmaSandboxProvenanceRequired.counts_for_refusal_throttle());
    assert!(
        !(AppError::CmaSandboxSlotOccupied {
            message: "cma_sandbox_account_slot_occupied",
            details: Box::new(serde_json::json!({})),
        })
        .counts_for_refusal_throttle()
    );

    let tool_err = crate::services::assistant_account_tools::error_result(
        AppError::CmaSandboxProvenanceRequired,
    );
    assert!(tool_err.is_error);
    assert_eq!(tool_err.value["error"], "cma_sandbox_provenance_required");
    assert_eq!(tool_err.value["error_code"], 13700);
    assert_eq!(
        tool_err.value["details"]["reason"],
        "sandbox_not_created_through_nyxid"
    );
    assert!(
        tool_err.value["details"]["hint"]
            .as_str()
            .unwrap()
            .contains("Create the Sandbox through NyxID")
    );

    // Omitting Idempotency-Key on a directly created Sandbox still surfaces provenance 409,
    // while omitting it on a tracked Sandbox surfaces 400 Idempotency-Key required.
    let f = ProxyFixture::new().await;
    f.insert_tracked_sandbox("sbx_tracked").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_direct",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_direct",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_tracked",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_tracked",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;

    let direct_keyless = f
        .call(
            "POST",
            "/api/v2/responses",
            None,
            Some(br#"{"conversation":"agt_direct","input":"Reply with OK.","stream":true}"#),
        )
        .await
        .unwrap_err();
    assert_eq!(
        direct_keyless.status_code(),
        axum::http::StatusCode::CONFLICT
    );
    assert_eq!(direct_keyless.error_code(), 13700);

    let tracked_keyless = f
        .call(
            "POST",
            "/api/v2/responses",
            None,
            Some(br#"{"conversation":"agt_tracked","input":"Reply with OK.","stream":true}"#),
        )
        .await
        .unwrap_err();
    assert_eq!(
        tracked_keyless.status_code(),
        axum::http::StatusCode::BAD_REQUEST
    );
    assert_eq!(tracked_keyless.error_code(), 1000);
    assert_eq!(
        tracked_keyless.response_body().message,
        "Bad request: CMA changes require a stable Idempotency-Key"
    );
    assert_eq!(f.base.post_count().await, 0);
    f.drop_db().await;
}

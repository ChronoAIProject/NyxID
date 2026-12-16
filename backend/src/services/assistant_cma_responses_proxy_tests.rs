use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::Request;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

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

const ASSET_PATH: &str = "/assets/index-I2XyNeuB.js";
const ASSET_ETAG: &str = "\"asset\"";
const ASSET_LEN: usize = 2_054_675;

async fn serve_asset(f: &ProxyFixture) -> bytes::Bytes {
    f.base
        .db
        .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.base.catalog.id},
            doc! {"$set": {"streaming_supported": true}},
        )
        .await
        .unwrap();
    let asset: bytes::Bytes = (0..ASSET_LEN).map(|i| (i % 251) as u8).collect();
    let file = asset.clone();
    Mock::given(method("GET"))
        .and(path(ASSET_PATH))
        .respond_with(move |request: &wiremock::Request| {
            let headers = &request.headers;
            if headers
                .get("if-none-match")
                .is_some_and(|v| v == ASSET_ETAG)
            {
                return ResponseTemplate::new(304).insert_header("etag", ASSET_ETAG);
            }
            let range = headers.get("range").and_then(|v| v.to_str().ok());
            let (status, bytes) = match range {
                _ if headers.get("if-range").is_some_and(|v| v != ASSET_ETAG) => {
                    (200, 0..ASSET_LEN)
                }
                Some("bytes=65536-") => (206, 65_536..ASSET_LEN),
                Some("bytes=0-99") => (206, 0..100),
                _ => (200, 0..ASSET_LEN),
            };
            let mut response = ResponseTemplate::new(status)
                .insert_header("etag", ASSET_ETAG)
                .insert_header("accept-ranges", "bytes");
            if status == 206 {
                response = response.insert_header(
                    "content-range",
                    format!("bytes {}-{}/{ASSET_LEN}", bytes.start, bytes.end - 1),
                );
            }
            response.set_body_raw(file[bytes].to_vec(), "application/javascript")
        })
        .mount(&f.base.server)
        .await;
    asset
}

#[tokio::test]
async fn cma_proxy_preserves_static_asset_ranges_and_validators() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let f = ProxyFixture::new().await;
    let asset = serve_asset(&f).await;
    let token = crate::crypto::jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &f.auth.user_id,
        "proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(f.state.clone());
    let app = private.with_state(f.state.clone());
    for (range, encoding, status, bytes) in [
        (
            Some("bytes=65536-"),
            "identity",
            StatusCode::PARTIAL_CONTENT,
            65_536..ASSET_LEN,
        ),
        (
            Some("bytes=0-99"),
            "gzip",
            StatusCode::PARTIAL_CONTENT,
            0..100,
        ),
        (Some("bytes=65536-"), "gzip", StatusCode::OK, 0..ASSET_LEN),
        (None, "identity", StatusCode::OK, 0..ASSET_LEN),
        (None, "identity", StatusCode::NOT_MODIFIED, 0..0),
    ] {
        let mut request = Request::builder()
            .uri(format!("/api/v1/proxy/s/cma{ASSET_PATH}"))
            .header("authorization", format!("Bearer {token}"))
            .header("user-agent", "curl/8.7.1")
            .header("accept", "*/*")
            .header("accept-encoding", encoding);
        if let Some(range) = range {
            request = request.header("range", range);
            if status == StatusCode::OK {
                request = request.header("if-range", "\"stale\"");
            }
        }
        if status == StatusCode::NOT_MODIFIED {
            request = request.header("if-none-match", ASSET_ETAG);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let requests = f.base.server.received_requests().await.unwrap();
        let sent = requests.last().expect("asset GET reached CMA");
        assert_eq!(
            sent.headers.get("range").map(|v| v.as_bytes()),
            range.map(str::as_bytes)
        );
        assert_eq!(sent.headers["accept-encoding"], encoding);
        assert_eq!(sent.headers["user-agent"], "curl/8.7.1");
        assert_eq!(sent.headers["accept"], "*/*");
        assert!(sent.headers.contains_key("x-nyxid-identity-token"));
        assert!(!sent.headers.contains_key("authorization"));
        assert!(sent.body.is_empty());
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["etag"], ASSET_ETAG);
        if status != StatusCode::NOT_MODIFIED {
            assert_eq!(response.headers()["accept-ranges"], "bytes");
            assert_eq!(
                response.headers()["content-length"],
                bytes.len().to_string()
            );
        }
        if status == StatusCode::PARTIAL_CONTENT {
            assert_eq!(
                response.headers()["content-range"],
                format!("bytes {}-{}/{ASSET_LEN}", bytes.start, bytes.end - 1)
            );
        } else {
            assert!(!response.headers().contains_key("content-range"));
        }
        let body = axum::body::to_bytes(response.into_body(), ASSET_LEN)
            .await
            .unwrap();
        assert!(body == asset[bytes]);
    }
    f.drop_db().await;
}

#[tokio::test]
async fn cma_machine_gateway_resumes_static_asset() {
    use crate::services::billing::BillingIngress;
    use crate::services::billing::route_inventory::BillingRoutePolicy;
    use crate::services::machine_gateway_service::Ingress;

    let f = ProxyFixture::new().await;
    let asset = serve_asset(&f).await;
    // The gateway supplies a stream even for a GET with no request body.
    let get = |body| {
        Request::builder()
            .uri(format!("/s/cma{ASSET_PATH}"))
            .header("range", "bytes=65536-")
            .extension(BillingRoutePolicy::Metered(BillingIngress::Proxy))
            .extension(Ingress {
                declared_id: f.auth.allowed_service_ids[0].clone(),
                job: None,
                git: None,
            })
            .body(body)
            .unwrap()
    };
    let send = async |request| {
        Box::pin(crate::handlers::proxy::proxy_request_by_slug_inner(
            &f.state,
            &f.auth,
            "cma",
            &ASSET_PATH[1..],
            request,
            &mut String::new(),
        ))
        .await
    };
    let mut upload = get(Body::from("x"));
    upload
        .headers_mut()
        .insert("content-length", "0".parse().unwrap());
    assert!(
        matches!(send(upload).await, Err(AppError::Forbidden(reason))
        if reason.starts_with("cma_operation_not_supported"))
    );
    assert!(f.base.server.received_requests().await.unwrap().is_empty());

    let empty = futures::stream::empty::<Result<bytes::Bytes, std::io::Error>>();
    let response = send(get(Body::from_stream(empty)))
        .await
        .expect("CMA download");
    let requests = f.base.server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers["range"], "bytes=65536-");
    assert!(requests[0].body.is_empty());
    assert_eq!(response.status(), 206);
    assert_eq!(response.headers()["accept-ranges"], "bytes");
    assert_eq!(
        response.headers()["content-range"],
        "bytes 65536-2054674/2054675"
    );
    let body = axum::body::to_bytes(response.into_body(), ASSET_LEN)
        .await
        .unwrap();
    assert!(body == asset[65_536..]);
    f.drop_db().await;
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
async fn cma_proxy_directly_created_sandbox_readable_and_writable_through_proxy() {
    let f = ProxyFixture::new().await;
    let double = ResponsesV2Double::default();
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-12-08T00:00:00Z"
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
    Mock::given(method("POST"))
        .and(path("/api/v2/responses"))
        .respond_with(double.clone())
        .mount(&f.base.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/agents/agt_direct/responses"))
        .respond_with(double.clone())
        .mount(&f.base.server)
        .await;
    for post_path in ["/api/v1/agents", "/api/v1/workspaces/wks_direct/agents"] {
        Mock::given(method("POST"))
            .and(path(post_path))
            .respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({
                "id": "op_direct",
                "status": "queued"
            })))
            .mount(&f.base.server)
            .await;
    }

    // Reads on the directly created Sandbox and Agent succeed through the proxy.
    for read_path in ["/api/v1/sandboxes/sbx_direct", "/api/v1/agents/agt_direct"] {
        let response = f.call("GET", read_path, None, None).await.unwrap();
        assert_eq!(response.status(), 200, "{read_path}");
    }

    for (index, (route, body, expected_status)) in [
        (
            "/api/v2/responses",
            br#"{"conversation":"agt_direct","input":"Reply with OK.","stream":true}"#.as_slice(),
            200,
        ),
        (
            "/api/v2/agents/agt_direct/responses",
            br#"{"input":"Reply with OK.","stream":true}"#.as_slice(),
            200,
        ),
        (
            "/api/v1/agents",
            br#"{"name":"direct-child","sandbox_id":"sbx_direct"}"#.as_slice(),
            202,
        ),
        (
            "/api/v1/agents",
            br#"{"name":"direct-ws-child","workspace_id":"wks_direct"}"#.as_slice(),
            202,
        ),
        (
            "/api/v1/workspaces/wks_direct/agents",
            br#"{"name":"direct-ws-path-child"}"#.as_slice(),
            202,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("direct-key-{index}");
        let response = f
            .call("POST", route, Some(&key), Some(body))
            .await
            .expect("personally owned linked Sandbox write must succeed");
        assert_eq!(response.status(), expected_status, "{route}");
    }

    assert_eq!(f.base.post_count().await, 5);
    assert_eq!(
        f.base
            .db
            .collection::<bson::Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0,
        "linked Sandbox writes must not persist NyxID sandbox rows"
    );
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
        .and(path("/api/v1/sandboxes/sbx_org"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_org",
            "owner": &f.base.owner,
            "organization_id": "org_1",
            "status": "active",
            "created_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_shared"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_shared",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_shared",
            "status": "ready"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_org"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_org",
            "owner": &f.base.owner,
            "sandbox_id": "sbx_org",
            "status": "ready"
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
            "/api/v2/responses",
            br#"{"conversation":"agt_shared","input":"hi","stream":true}"#.as_slice(),
        ),
        (
            "/api/v2/responses",
            br#"{"conversation":"agt_org","input":"hi","stream":true}"#.as_slice(),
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
            br#"{"name":"x","sandbox_id":"sbx_org"}"#.as_slice(),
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
        assert_eq!(response.message, "Not found: Sandbox not found", "{route}");
        assert!(response.details.is_none(), "{route}");
    }

    // NyxBot Agent registration also conceals foreign, shared, org, and missing Agents.
    let gateway = CatalogCmaGateway::from_parts(
        &f.base.db,
        &f.base.jwt,
        &f.base.config,
        &f.base.catalog.id,
    );
    for agent_id in [
        "agt_missing",
        "agt_forbidden",
        "agt_foreign",
        "agt_shared",
        "agt_org",
    ] {
        let error = crate::services::assistant_cma_agent_service::register_live(
            &f.base.db,
            &gateway,
            &f.base.owner,
            agent_id,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.status_code(),
            axum::http::StatusCode::NOT_FOUND,
            "register_live {agent_id}"
        );
        assert_eq!(error.error_code(), 1003, "register_live {agent_id}");
        assert_eq!(
            error.response_body().message,
            "Not found: Sandbox not found",
            "register_live {agent_id}"
        );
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

    // Personally owned linked Sandbox is also eligible and forwards stream:false to CMA 422.
    let direct_response = f
        .call(
            "POST",
            "/api/v2/responses",
            Some("stream-false-direct"),
            Some(br#"{"conversation":"agt_direct","input":"Reply with OK.","stream":false}"#),
        )
        .await
        .expect("linked personal Sandbox stream:false should forward to CMA");
    assert_eq!(direct_response.status(), 422);
    let direct_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(direct_response.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(direct_json["error"]["code"], "stream_required");
    assert_eq!(double.state.lock().unwrap().stream_required_rejections, 3);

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
    assert_eq!(f.base.post_count().await, 3);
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
async fn cma_proxy_slot_throttle_and_keyless_linked_vs_tracked_behavior() {
    assert!(
        !(AppError::CmaSandboxSlotOccupied {
            message: "cma_sandbox_account_slot_occupied",
            details: Box::new(serde_json::json!({})),
        })
        .counts_for_refusal_throttle()
    );

    // Omitting Idempotency-Key passes through on a linked CMA Sandbox, while
    // omitting it on a tracked NyxID Sandbox still surfaces 400 Idempotency-Key required.
    let f = ProxyFixture::new().await;
    f.insert_tracked_sandbox("sbx_tracked").await;
    let double = ResponsesV2Double::default();
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-12-08T00:00:00Z"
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
    Mock::given(method("POST"))
        .and(path("/api/v2/responses"))
        .respond_with(double)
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
        .expect("keyless request on linked Sandbox passes through");
    assert_eq!(direct_keyless.status(), 200);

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
    assert_eq!(f.base.post_count().await, 1);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_post_cutoff_linked_sandbox_allows_proxy_writes_agent_registration_and_attachment_save() {
    let f = ProxyFixture::new().await;
    let double = ResponsesV2Double::default();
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
            "workspace_id": "wks_direct",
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
    for route in ["/api/v2/responses", "/api/v2/agents/agt_direct/responses"] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(double.clone())
            .mount(&f.base.server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({
            "id": "op_direct_agent",
            "status": "queued"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sandboxes/sbx_direct/revive"))
        .respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "reviving"
        })))
        .mount(&f.base.server)
        .await;
    let payload = b"linked attachment payload";
    let expected_sha = hex::encode(Sha256::digest(payload));
    Mock::given(method("POST"))
        .and(path("/api/v1/agents/agt_direct/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "path": "uploads/linked.txt",
            "size_bytes": payload.len(),
            "sha256": expected_sha
        })))
        .mount(&f.base.server)
        .await;

    let resp = f
        .call(
            "POST",
            "/api/v2/agents/agt_direct/responses",
            Some("linked-resp-stream-true"),
            Some(br#"{"input":"Reply with OK.","stream":true}"#),
        )
        .await
        .expect("post-cutoff linked Sandbox Responses v2 stream:true must succeed");
    assert_eq!(resp.status(), 200);

    let resp_false = f
        .call(
            "POST",
            "/api/v2/agents/agt_direct/responses",
            Some("linked-resp-stream-false"),
            Some(br#"{"input":"Reply with OK.","stream":false}"#),
        )
        .await
        .expect("post-cutoff linked Sandbox Responses v2 stream:false must forward to CMA");
    assert_eq!(resp_false.status(), 422);

    let created = f
        .call(
            "POST",
            "/api/v1/agents",
            Some("linked-create-agent"),
            Some(br#"{"name":"direct-child","sandbox_id":"sbx_direct"}"#),
        )
        .await
        .expect("Agent creation in post-cutoff linked Sandbox must succeed");
    assert_eq!(created.status(), 202);

    let revived = f
        .call(
            "POST",
            "/api/v1/sandboxes/sbx_direct/revive",
            Some("linked-revive"),
            Some(br#"{}"#),
        )
        .await
        .expect("revive on post-cutoff linked Sandbox must succeed");
    assert_eq!(revived.status(), 202);

    let gateway = CatalogCmaGateway::from_parts(
        &f.base.db,
        &f.base.jwt,
        &f.base.config,
        &f.base.catalog.id,
    );
    let registered = crate::services::assistant_cma_agent_service::register_live(
        &f.base.db,
        &gateway,
        &f.base.owner,
        "agt_direct",
        None,
    )
    .await
    .expect("register_live must accept Agent in post-cutoff linked Sandbox");
    assert_eq!(registered.cma_agent_id, "agt_direct");
    assert_eq!(registered.cma_sandbox_id.as_deref(), Some("sbx_direct"));
    let saved = crate::services::assistant_cma_tools::write_attachment_to_created_parent(
        &f.base.db,
        &gateway,
        &f.base.owner,
        &registered,
        "uploads/linked.txt",
        payload,
    )
    .await
    .expect("attachment save to Agent in linked Sandbox must succeed");
    assert_eq!(saved.path, "uploads/linked.txt");
    assert_eq!(saved.size_bytes, payload.len() as u64);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_linked_sandboxes_never_consume_nyxid_creation_slot() {
    let f = ProxyFixture::new().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .and(wiremock::matchers::query_param("exclude_retired", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [
                {
                    "id": "sbx_direct_one",
                    "owner": &f.base.owner,
                    "name": "Direct One",
                    "status": "active",
                    "created_at": "2026-12-08T00:00:00Z"
                },
                {
                    "id": "sbx_direct_two",
                    "owner": &f.base.owner,
                    "name": "Direct Two",
                    "status": "paused",
                    "created_at": "2026-12-08T01:00:00Z"
                }
            ],
            "next": null
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/sandboxes"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "sbx_nyxid_one",
            "owner": &f.base.owner,
            "name": "NyxID Sandbox",
            "status": "active"
        })))
        .mount(&f.base.server)
        .await;

    let gateway = CatalogCmaGateway::from_parts(
        &f.base.db,
        &f.base.jwt,
        &f.base.config,
        &f.base.catalog.id,
    );
    let before = sandboxes::list_live(&f.base.db, &gateway, &f.base.owner, None)
        .await
        .unwrap();
    assert_eq!(before.occupied, 0);
    assert_eq!(before.limit, 1);
    assert!(!before.conflict);
    assert_eq!(before.sandboxes.len(), 2);
    assert!(
        before
            .sandboxes
            .iter()
            .all(|s| s.created_via == sandboxes::SandboxOrigin::Cma && !s.occupies_account_slot)
    );

    let created = f
        .call(
            "POST",
            "/api/v1/sandboxes",
            Some("nyxid-slot-1"),
            Some(br#"{"machine_included":false}"#),
        )
        .await
        .expect("owner with two linked Sandboxes must still create one NyxID Sandbox");
    assert_eq!(created.status(), 201);

    let second = f
        .call(
            "POST",
            "/api/v1/sandboxes",
            Some("nyxid-slot-2"),
            Some(br#"{"machine_included":false}"#),
        )
        .await
        .unwrap_err();
    assert_eq!(second.status_code(), axum::http::StatusCode::CONFLICT);
    assert_eq!(
        second.response_body().message,
        "Conflict: cma_sandbox_account_slot_occupied"
    );
    f.drop_db().await;
}

#[tokio::test]
async fn cma_list_and_management_surface_linked_sandboxes_and_refuse_tracked_mutations() {
    use crate::handlers::assistant_cma_sandboxes::{
        self as web, Command, CommandRequest, GenerationRequest, LabelRequest, PageQuery,
    };
    use axum::extract::{Path, Query, State};

    let f = ProxyFixture::new().await;
    f.insert_tracked_sandbox("sbx_tracked").await;
    crate::services::feature_flag_service::set_platform_override(
        &f.base.db,
        crate::services::feature_flag_service::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::User(f.base.owner.clone()),
        true,
        &f.base.owner,
    )
    .await
    .unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .and(wiremock::matchers::query_param("exclude_retired", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [
                {
                    "id": "sbx_tracked",
                    "owner": &f.base.owner,
                    "name": "Tracked Sandbox",
                    "status": "active"
                },
                {
                    "id": "sbx_direct",
                    "owner": &f.base.owner,
                    "name": "Direct CMA Sandbox",
                    "status": "active",
                    "created_at": "2026-12-08T00:00:00Z"
                },
                {
                    "id": "sbx_retired",
                    "owner": &f.base.owner,
                    "name": "Old Retired",
                    "status": "retired",
                    "retired_at": "2026-12-07T00:00:00Z"
                },
                {
                    "id": "sbx_shared",
                    "owner": &f.base.owner,
                    "access": "shared",
                    "name": "Shared",
                    "status": "active"
                },
                {
                    "id": "sbx_foreign",
                    "owner": "other-owner",
                    "name": "Foreign",
                    "status": "active"
                },
                {
                    "id": "sbx_org",
                    "owner": &f.base.owner,
                    "organization_id": "org_1",
                    "name": "Org",
                    "status": "active"
                }
            ],
            "next": null
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_tracked",
            "owner": &f.base.owner,
            "name": "Tracked Sandbox",
            "status": "active"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "name": "Direct CMA Sandbox",
            "status": "active",
            "created_at": "2026-12-08T00:00:00Z"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "events": [{"id":"ev_1","sequence":1,"type":"status_changed","status":"active"}],
            "next": null
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_shared"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_shared",
            "owner": &f.base.owner,
            "access": "shared",
            "status": "active"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_foreign"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_foreign",
            "owner": "other-owner",
            "status": "active"
        })))
        .mount(&f.base.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.base.server)
        .await;

    let mut human = crate::test_utils::test_auth_user(&f.base.owner);
    human.auth_method = crate::mw::auth::AuthMethod::Session;
    let listed = web::list(
        State(f.state.clone()),
        human.clone(),
        Query(PageQuery::default()),
    )
    .await
    .unwrap()
    .0;
    assert!(listed.inventory_complete);
    assert_eq!(listed.occupied, 1);
    assert_eq!(listed.limit, 1);
    assert!(!listed.conflict);
    assert_eq!(listed.sandboxes.len(), 2);
    assert_eq!(listed.sandboxes[0].cma_sandbox_id.as_deref(), Some("sbx_tracked"));
    assert_eq!(listed.sandboxes[0].created_via, sandboxes::SandboxOrigin::Nyxid);
    assert!(listed.sandboxes[0].occupies_account_slot);
    assert_eq!(listed.sandboxes[1].id, "sbx_direct");
    assert_eq!(listed.sandboxes[1].cma_sandbox_id.as_deref(), Some("sbx_direct"));
    assert_eq!(listed.sandboxes[1].created_via, sandboxes::SandboxOrigin::Cma);
    assert!(!listed.sandboxes[1].occupies_account_slot);

    let detail = web::detail(
        State(f.state.clone()),
        human.clone(),
        Path("sbx_direct".into()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(detail.id, "sbx_direct");
    assert_eq!(detail.created_via, sandboxes::SandboxOrigin::Cma);
    assert!(!detail.occupies_account_slot);

    let events = web::events(
        State(f.state.clone()),
        human.clone(),
        Path("sbx_direct".into()),
        Query(PageQuery::default()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(events.events.len(), 1);

    // Tracked-only management mutations refuse linked CMA Sandboxes with 409.
    let rename_err = web::label(
        State(f.state.clone()),
        human.clone(),
        Path("sbx_direct".into()),
        axum::Json(LabelRequest {
            generation: 1,
            label: "Renamed".into(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(rename_err.status_code(), axum::http::StatusCode::CONFLICT);
    assert!(
        rename_err
            .response_body()
            .message
            .contains("This Sandbox was created at CMA; manage it there")
    );

    let mut headers = axum::http::HeaderMap::new();
    headers.insert("idempotency-key", "mgmt-key".parse().unwrap());
    let pause_err = web::commands(
        State(f.state.clone()),
        human.clone(),
        Path("sbx_direct".into()),
        headers.clone(),
        axum::Json(CommandRequest {
            generation: 1,
            command: Command::Pause,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(pause_err.status_code(), axum::http::StatusCode::CONFLICT);
    assert!(
        pause_err
            .response_body()
            .message
            .contains("This Sandbox was created at CMA; manage it there")
    );

    let retire_err = web::retire(
        State(f.state.clone()),
        human.clone(),
        Path("sbx_direct".into()),
        headers.clone(),
        axum::Json(GenerationRequest { generation: 1 }),
    )
    .await
    .unwrap_err();
    assert_eq!(retire_err.status_code(), axum::http::StatusCode::CONFLICT);
    assert!(
        retire_err
            .response_body()
            .message
            .contains("This Sandbox was created at CMA; manage it there")
    );

    // Foreign, shared, and missing Sandboxes stay concealed 404 across all management routes.
    for hidden_id in ["sbx_shared", "sbx_foreign", "sbx_missing"] {
        assert_eq!(
            web::detail(
                State(f.state.clone()),
                human.clone(),
                Path(hidden_id.into()),
            )
            .await
            .unwrap_err()
            .status_code(),
            axum::http::StatusCode::NOT_FOUND,
            "detail {hidden_id}"
        );
        assert_eq!(
            web::retire(
                State(f.state.clone()),
                human.clone(),
                Path(hidden_id.into()),
                headers.clone(),
                axum::Json(GenerationRequest { generation: 1 }),
            )
            .await
            .unwrap_err()
            .status_code(),
            axum::http::StatusCode::NOT_FOUND,
            "retire {hidden_id}"
        );
    }

    assert_eq!(f.base.post_count().await, 0);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_linked_sandbox_live_recheck_blocks_revoked_ownership_and_retiring_attachment() {
    let f = ProxyFixture::new().await;
    let payload = b"hello linked";
    let sha = hex::encode(Sha256::digest(payload));
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "active",
            "created_at": "2026-12-08T00:00:00Z"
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
    Mock::given(method("POST"))
        .and(path("/api/v1/agents/agt_direct/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "path": "uploads/a.txt",
            "size_bytes": payload.len(),
            "sha256": sha
        })))
        .mount(&f.base.server)
        .await;

    let gateway = CatalogCmaGateway::from_parts(
        &f.base.db,
        &f.base.jwt,
        &f.base.config,
        &f.base.catalog.id,
    );
    let agent = crate::services::assistant_cma_agent_service::register_live(
        &f.base.db,
        &gateway,
        &f.base.owner,
        "agt_direct",
        None,
    )
    .await
    .unwrap();
    assert_eq!(agent.sandbox_generation, None);

    // Flip live ownership in CMA to shared: no cached ownership may survive.
    f.base.server.reset().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "access": "shared",
            "status": "active"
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

    let err = crate::services::assistant_cma_tools::write_attachment_to_created_parent(
        &f.base.db,
        &gateway,
        &f.base.owner,
        &agent,
        "uploads/a.txt",
        payload,
    )
    .await
    .unwrap_err();
    assert_eq!(err.status_code(), axum::http::StatusCode::NOT_FOUND);

    let proxy_err = f
        .call(
            "POST",
            "/api/v2/responses",
            Some("revoked-key"),
            Some(br#"{"conversation":"agt_direct","input":"hi","stream":true}"#),
        )
        .await
        .unwrap_err();
    assert_eq!(proxy_err.status_code(), axum::http::StatusCode::NOT_FOUND);

    // Retiring linked Sandbox blocks attachment save with cma_sandbox_retiring.
    f.base.server.reset().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct",
            "owner": &f.base.owner,
            "status": "retiring"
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

    let retiring_err = crate::services::assistant_cma_tools::write_attachment_to_created_parent(
        &f.base.db,
        &gateway,
        &f.base.owner,
        &agent,
        "uploads/a.txt",
        payload,
    )
    .await
    .unwrap_err();
    assert_eq!(retiring_err.status_code(), axum::http::StatusCode::CONFLICT);
    assert!(retiring_err.to_string().contains("cma_sandbox_retiring"));
    assert_eq!(f.base.post_count().await, 0);
    f.drop_db().await;
}

#[tokio::test]
async fn cma_list_resources_tool_surfaces_nyxid_and_linked_sandboxes_and_agents() {
    use crate::models::downstream_service::DownstreamService;
    use crate::services::{assistant_authority_tests::orchestrator_fixture, assistant_cma_tools};

    let f = orchestrator_fixture("cma_list_resources_linked").await;
    let server = wiremock::MockServer::start().await;
    let db = &f.state.db;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "cma".into();
    catalog.base_url = server.uri();
    catalog.identity_propagation_mode = "jwt".into();
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    db.collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id": &f.row.credential_api_key_id},
            doc! {"$set": {"allow_all_services": true}},
        )
        .await
        .unwrap();
    crate::services::feature_flag_service::set_platform_override(
        db,
        crate::services::feature_flag_service::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let now = Utc::now();
    db.collection::<bson::Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": uuid::Uuid::new_v4().to_string(),
            "user_id": &f.owner,
            "cma_service_id": &catalog.id,
            "label": "Tracked Sandbox",
            "cma_sandbox_id": "sbx_tracked",
            "occupies_account_slot": true,
            "admission_state": "associated",
            "observation_state": "ready",
            "creation_ref": uuid::Uuid::new_v4().to_string(),
            "generation": 1_i64,
            "agent_reference_version": 0_i64,
            "source": sandboxes::NYXID_CREATED_SOURCE,
            "submission_state": "confirmed",
            "created_at": bson::DateTime::from_chrono(now),
            "updated_at": bson::DateTime::from_chrono(now),
        })
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .and(wiremock::matchers::query_param("exclude_retired", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [
                {"id": "sbx_tracked", "owner": &f.owner, "name": "Tracked Sandbox", "status": "active"},
                {"id": "sbx_direct", "owner": &f.owner, "name": "Direct CMA Sandbox", "status": "active", "created_at": "2026-12-08T00:00:00Z"},
                {"id": "sbx_shared", "owner": &f.owner, "access": "shared", "name": "Shared Sandbox", "status": "active"}
            ],
            "next": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_tracked", "owner": &f.owner, "name": "Tracked Sandbox", "status": "active"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sbx_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "sbx_direct", "owner": &f.owner, "name": "Direct CMA Sandbox", "status": "active", "created_at": "2026-12-08T00:00:00Z"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "agents": [
                {"id": "agt_tracked", "owner": &f.owner, "sandbox_id": "sbx_tracked", "title": "Tracked Agent", "status": "ready"},
                {"id": "agt_direct", "owner": &f.owner, "sandbox_id": "sbx_direct", "title": "Direct Agent", "status": "ready"},
                {"id": "agt_shared", "owner": &f.owner, "sandbox_id": "sbx_shared", "title": "Shared Agent", "status": "ready"}
            ],
            "next": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_tracked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_tracked", "owner": &f.owner, "sandbox_id": "sbx_tracked", "title": "Tracked Agent", "status": "ready"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents/agt_direct"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "agt_direct", "owner": &f.owner, "sandbox_id": "sbx_direct", "title": "Direct Agent", "status": "ready"
        })))
        .mount(&server)
        .await;

    let result = assistant_cma_tools::execute(
        &f.tools(),
        &f.chat,
        "list_cma_resources",
        &serde_json::json!({}),
    )
    .await
    .expect("list_cma_resources must succeed with tracked and linked Sandboxes");
    assert!(!result.is_error);
    assert!(result.value.to_string().len() <= 64 * 1024);

    let sandboxes_out = result.value["sandboxes"]["sandboxes"].as_array().unwrap();
    assert_eq!(sandboxes_out.len(), 2);
    assert_eq!(sandboxes_out[0]["cma_sandbox_id"], "sbx_tracked");
    assert_eq!(sandboxes_out[0]["created_via"], "nyxid");
    assert_eq!(sandboxes_out[0]["occupies_account_slot"], true);
    assert_eq!(sandboxes_out[1]["id"], "sbx_direct");
    assert_eq!(sandboxes_out[1]["cma_sandbox_id"], "sbx_direct");
    assert_eq!(sandboxes_out[1]["created_via"], "cma");
    assert_eq!(sandboxes_out[1]["occupies_account_slot"], false);
    assert_eq!(result.value["sandboxes"]["occupied"], 1);
    assert_eq!(result.value["sandboxes"]["limit"], 1);

    let agents_out = result.value["agents"].as_array().unwrap();
    assert_eq!(agents_out.len(), 2);
    assert_eq!(agents_out[0]["agent_id"], "agt_tracked");
    assert_eq!(agents_out[0]["created_via"], "nyxid");
    assert_eq!(agents_out[1]["agent_id"], "agt_direct");
    assert_eq!(agents_out[1]["created_via"], "cma");
    db.drop().await.unwrap();
}

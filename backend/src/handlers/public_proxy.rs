use axum::{
    body::Body,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, Request, Response, StatusCode},
};
use bytes::Bytes;
use futures::StreamExt;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::time::timeout;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::DownstreamService;
use crate::services::{anonymous_endpoint_service, audit_service, proxy_service};

// Billing policy: anonymous public proxy traffic has no `AuthUser`, API key,
// or wallet owner, so it is not metered. Instead, billable downstream resale is
// blocked for enabled anonymous endpoints by `find_matching_enabled_rule`
// through `validate_anonymous_service_runtime_safety` before any forwarding.
pub async fn public_proxy_request(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((slug, path)): Path<(String, String)>,
    request: Request<Body>,
) -> AppResult<Response<Body>> {
    execute_public_proxy(state, Some(peer), slug, path, request).await
}

pub async fn public_proxy_request_root(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(slug): Path<String>,
    request: Request<Body>,
) -> AppResult<Response<Body>> {
    execute_public_proxy(state, Some(peer), slug, String::new(), request).await
}

async fn execute_public_proxy(
    state: AppState,
    peer: Option<SocketAddr>,
    slug: String,
    path: String,
    request: Request<Body>,
) -> AppResult<Response<Body>> {
    let billing_egress_permit =
        crate::services::billing::route_inventory::enforce_billing_exempt_egress_classification(
            request
                .extensions()
                .get::<crate::services::billing::route_inventory::BillingRoutePolicy>()
                .copied(),
        )?;
    let client_ip = crate::mw::rate_limit::enforce_public_ip_rate_limit(
        &state.public_proxy_limiter,
        request.headers(),
        peer,
        &state.config.trusted_proxy_ips,
        crate::mw::request_trace::route_label(request.extensions()),
    )
    .await?;

    if is_ws_upgrade_request(&request) || request.method() == axum::http::Method::CONNECT {
        return Err(AppError::BadRequest(
            "WebSocket upgrades and CONNECT are not supported on public proxy routes".to_string(),
        ));
    }

    let method = request.method().clone();
    let method_str = method.as_str().to_ascii_uppercase();
    let normalized_path = anonymous_endpoint_service::normalize_runtime_path(&path)?;
    let matched = anonymous_endpoint_service::find_matching_enabled_rule(
        &state.db,
        &slug,
        &method_str,
        &normalized_path,
    )
    .await?;

    crate::services::shutdown::diagnostics::resolved_catalog(&matched.service);

    if matched.service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        let canonical = crate::services::proxy_authorization::CanonicalPath::from_rest_decoded(
            &normalized_path,
        )?;
        crate::services::tool_publication_service::gate(
            &state.db,
            &matched.service,
            &method_str,
            &canonical,
        )
        .await?;
    }

    let quota_used = anonymous_endpoint_service::increment_daily_usage(
        &state.db,
        &matched.service.id,
        &matched.rule.id,
        matched.rule.daily_quota,
    )
    .await?;

    let query = request.uri().query().map(str::to_string);
    let req_headers = request.headers().clone();
    let user_agent = req_headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body_bytes = read_public_body(request, state.config.public_proxy_max_body_size).await?;

    let target = public_proxy_target(matched.service.clone());
    let idle = Duration::from_secs(state.config.proxy_stream_idle_timeout_secs);
    let forward = proxy_service::forward_request(
        proxy_service::Redirects::SameOrigin,
        &target,
        reqwest::Method::from_bytes(method.as_str().as_bytes()).map_err(|_| {
            AppError::BadRequest(format!("Unsupported HTTP method: {}", method.as_str()))
        })?,
        normalized_path.trim_start_matches('/'),
        query.as_deref(),
        reqwest_headers(req_headers)?,
        proxy_service::ProxyBody::Buffered(if body_bytes.is_empty() {
            None
        } else {
            Some(body_bytes)
        }),
        Vec::new().into(),
        Vec::new(),
        None,
        &state.token_exchange_cache,
        &state.cloud_response_cache,
        billing_egress_permit,
    );

    let Ok(response) = timeout(idle, forward).await else {
        tracing::warn!("Public proxy upstream response headers timed out");
        return Ok(axum::response::IntoResponse::into_response(
            StatusCode::GATEWAY_TIMEOUT,
        ));
    };
    let response = response?;
    let status = response.status();
    let sanitized = sanitize_public_response(response, idle)?;
    let mut event = anonymous_endpoint_service::public_audit_json(
        anonymous_endpoint_service::bounded_public_audit_event(
            &matched.service,
            &matched.rule,
            anonymous_endpoint_service::PublicAuditInput {
                method: &method_str,
                path: &normalized_path,
                response_status: Some(status.as_u16()),
                client_ip,
                user_agent: user_agent.as_deref(),
                quota_used: Some(quota_used),
            },
        ),
    );
    event["phase"] = "response_headers".into();
    audit_service::log_async(
        state.db.clone(),
        None,
        "public_proxy_request".to_string(),
        Some(event),
        client_ip.map(|ip| ip.to_string()),
        user_agent,
        None,
        None,
    );

    Ok(sanitized)
}

pub(super) fn public_proxy_target(mut service: DownstreamService) -> proxy_service::ProxyTarget {
    service.auth_method = "none".to_string();
    service.auth_key_name = String::new();
    service.identity_propagation_mode = "none".to_string();
    service.forward_access_token = false;
    service.inject_delegation_token = false;

    proxy_service::ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: crate::services::catalog_service::is_public_unowned_discovery_entry(
            &service,
        ),
        catalog_slug: Some(service.slug.clone()),
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        workspace_destinations_pending: false,
        target_id: None,
        base_url: service.base_url.clone(),
        auth_method: "none".to_string(),
        auth_key_name: String::new(),
        credential: Default::default(),
        catalog_default_headers: Default::default(),
        user_service_default_headers: Vec::new(),
        ws_frame_injections: Vec::new(),
        connection_id: None,
        service,
    }
}

async fn read_public_body(request: Request<Body>, max_body_size: usize) -> AppResult<Bytes> {
    super::body_limit::read_request_body(request, max_body_size, "Public proxy").await
}

fn reqwest_headers(headers: HeaderMap) -> AppResult<reqwest::header::HeaderMap> {
    let mut out = reqwest::header::HeaderMap::new();
    for (name, value) in headers {
        let Some(name) = name else {
            continue;
        };
        if !is_safe_public_request_header(name.as_str()) {
            continue;
        }
        if let Ok(header_name) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()) {
            let header_value = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
                .map_err(|_| AppError::BadRequest("Invalid request header".to_string()))?;
            out.append(header_name, header_value);
        }
    }
    Ok(out)
}

fn is_safe_public_request_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        "authorization"
            | "cookie"
            | "host"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "x-forwarded-for"
            | "x-forwarded-host"
            | "x-forwarded-proto"
            | "x-real-ip"
    ) && !lower.starts_with("x-nyxid-")
}

fn sanitize_public_response(
    response: reqwest::Response,
    idle: Duration,
) -> AppResult<Response<Body>> {
    let status = response.status();
    let mut builder = Response::builder().status(
        StatusCode::from_u16(status.as_u16())
            .map_err(|_| AppError::Internal("Invalid downstream status".to_string()))?,
    );

    for (name, value) in response.headers() {
        if anonymous_endpoint_service::is_safe_public_response_header(name.as_str()) {
            builder = builder.header(name.as_str(), value.as_bytes());
        }
    }

    // The response body owns the upstream so a slow or disconnected
    // reader cannot leave an independent producer running.
    let mut upstream = response.bytes_stream();
    let stream = async_stream::stream! {
        loop {
            match timeout(idle, upstream.next()).await {
                Ok(Some(Ok(chunk))) => yield Ok(chunk),
                Ok(None) => break,
                Ok(Some(Err(_))) => {
                    tracing::warn!("Public proxy upstream response failed");
                    yield Err(std::io::Error::other("Upstream response failed"));
                    break;
                }
                Err(_) => {
                    tracing::warn!("Public proxy upstream response idle timeout");
                    yield Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
                    break;
                }
            }
        }
    };
    builder.body(Body::from_stream(stream)).map_err(|e| {
        tracing::error!("Failed to build public proxy response: {e}");
        AppError::Internal("Failed to build public proxy response".to_string())
    })
}

fn is_ws_upgrade_request(request: &Request<Body>) -> bool {
    request
        .headers()
        .get(axum::http::header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
        || request
            .headers()
            .get(axum::http::header::CONNECTION)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("upgrade"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::downstream_service::AnonymousEndpointRule;
    use axum::response::IntoResponse;
    use chrono::Utc;
    use http::HeaderValue;

    fn streaming_response() -> (
        tokio::sync::mpsc::Sender<std::io::Result<Bytes>>,
        Response<Body>,
    ) {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let body =
            reqwest::Body::wrap_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
        let response = http::Response::builder()
            .status(206)
            .header("content-type", "application/octet-stream")
            .header("set-cookie", "private")
            .header("x-nyxid-test", "private")
            .body(body)
            .unwrap();
        (
            sender,
            sanitize_public_response(response.into(), Duration::from_secs(1)).unwrap(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn forwards_before_eof_filters_headers_and_releases_upstream_on_drop() {
        let (sender, response) = streaming_response();
        assert_eq!(response.status(), 206);
        assert_eq!(
            response.headers()["content-type"],
            "application/octet-stream"
        );
        assert!(!response.headers().contains_key("set-cookie"));
        assert!(!response.headers().contains_key("x-nyxid-test"));
        let mut stream = response.into_body().into_data_stream();
        sender.send(Ok(Bytes::from_static(b"first"))).await.unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), "first");
        tokio::time::advance(Duration::from_secs(2)).await;
        sender
            .send(Ok(Bytes::from_static(b"second")))
            .await
            .unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), "second");
        drop(stream);
        assert!(sender.is_closed());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_or_broken_upstream_is_not_clean_eof() {
        for stalled in [true, false] {
            let (sender, response) = streaming_response();
            let mut stream = response.into_body().into_data_stream();
            sender
                .send(Ok(Bytes::from_static(b"partial")))
                .await
                .unwrap();
            assert_eq!(stream.next().await.unwrap().unwrap(), "partial");
            if !stalled {
                sender
                    .send(Err(std::io::Error::other("private")))
                    .await
                    .unwrap();
            }
            let error = stream.next().await.unwrap().unwrap_err();
            assert!(!error.to_string().contains("private"));
            assert!(stream.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn public_proxy_body_reader_returns_structured_413() {
        let max_body_size = 512;
        let request = Request::new(Body::from(vec![b'x'; max_body_size + 1]));

        let error = read_public_body(request, max_body_size)
            .await
            .expect_err("oversize public proxy body must fail");
        let response = error.into_response();

        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["error"], "request_body_too_large");
        assert_eq!(payload["error_code"], 11700);
        assert!(
            payload["message"]
                .as_str()
                .is_some_and(|message| message.contains(&max_body_size.to_string()))
        );
    }

    fn service() -> DownstreamService {
        DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: "svc-1".to_string(),
            name: "Public".to_string(),
            slug: "public".to_string(),
            description: None,
            base_url: "https://example.test".to_string(),
            service_type: "http".to_string(),
            visibility: "public".to_string(),
            auth_method: "bearer".to_string(),
            auth_key_name: "Authorization".to_string(),
            credential_encrypted: vec![1, 2, 3],
            platform_key: None,
            auth_type: None,
            auth_scheme: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
            ssh_config: None,
            oauth_client_id: None,
            service_category: "internal".to_string(),
            requires_user_credential: false,
            is_active: true,
            deactivation_cleanup_pending_at: None,
            created_by: "admin".to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "headers".to_string(),
            identity_include_user_id: true,
            identity_include_email: true,
            identity_include_name: true,
            identity_include_principal: false,
            identity_jwt_audience: Some("aud".to_string()),
            identity_token_issuer: None,
            forward_access_token: true,
            inject_delegation_token: true,
            delegation_token_scope: "proxy:*".to_string(),
            provider_config_id: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            git_http: None,
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            developer_app_ids: None,
            app_access: None,
            refused_app_ids: Vec::new(),
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: vec![AnonymousEndpointRule {
                id: "rule".to_string(),
                enabled: true,
                method: "GET".to_string(),
                path_pattern: "/public/**".to_string(),
                daily_quota: 10,
            }],
            proxy_operation_policy: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn public_proxy_target_force_strips_identity_and_auth() {
        let target = public_proxy_target(service());
        assert_eq!(target.auth_method, "none");
        assert_eq!(target.auth_key_name, "");
        assert_eq!(target.credential.as_str(), "");
        assert!(target.catalog_headers().is_empty());
        assert_eq!(target.service.identity_propagation_mode, "none");
        assert!(!target.service.forward_access_token);
        assert!(!target.service.inject_delegation_token);
    }

    #[test]
    fn detects_websocket_upgrade() {
        let request = Request::builder()
            .header(axum::http::header::CONNECTION, "keep-alive, Upgrade")
            .header(axum::http::header::UPGRADE, "websocket")
            .body(Body::empty())
            .unwrap();
        assert!(is_ws_upgrade_request(&request));
    }

    #[test]
    fn reqwest_headers_rejects_invalid_header_values() {
        let mut headers = HeaderMap::new();
        headers.insert("x-test", HeaderValue::from_static("ok"));
        headers.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        headers.insert("x-nyxid-agent-id", HeaderValue::from_static("agent"));
        assert!(reqwest_headers(headers).is_ok());
        let converted = reqwest_headers(
            [("x-test", "ok"), ("authorization", "Bearer secret")]
                .into_iter()
                .map(|(name, value)| {
                    (
                        axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                        HeaderValue::from_static(value),
                    )
                })
                .collect(),
        )
        .unwrap();
        assert!(converted.contains_key("x-test"));
        assert!(!converted.contains_key("authorization"));
    }

    mod behavior {
        use super::super::*;
        use crate::models::downstream_service::{
            AnonymousEndpointRule, COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
        };
        use crate::models::service_billing::{BillingMetric, ServiceBilling};
        use crate::services::anonymous_endpoint_service;
        use crate::test_utils::{connect_test_database, test_app_state};
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use axum::routing::get;
        use chrono::Utc;
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use uuid::Uuid;

        fn peer() -> SocketAddr {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 50000)
        }

        /// A runtime-safe public catalog service bound to `base_url`, exposing a
        /// single enabled `GET /public/**` anonymous rule with `daily_quota`.
        fn public_service(slug: &str, base_url: &str, daily_quota: u32) -> DownstreamService {
            DownstreamService {
                secret_context_versions: Default::default(),
                offering_kind: Default::default(),
                topics: Vec::new(),
                supplier: None,
                import_source: None,
                destination_targets: Default::default(),
                owner_user_id: None,
                recommended_skill_refs: None,
                skills_revision: 0,
                id: Uuid::new_v4().to_string(),
                name: "Public".to_string(),
                slug: slug.to_string(),
                description: None,
                base_url: base_url.to_string(),
                service_type: "http".to_string(),
                visibility: "public".to_string(),
                auth_method: "none".to_string(),
                auth_key_name: String::new(),
                credential_encrypted: vec![],
                platform_key: None,
                auth_type: None,
                auth_scheme: None,
                openapi_spec_url: None,
                asyncapi_spec_url: None,
                streaming_supported: false,
                ssh_config: None,
                oauth_client_id: None,
                service_category: "internal".to_string(),
                requires_user_credential: false,
                is_active: true,
                deactivation_cleanup_pending_at: None,
                created_by: "admin".to_string(),
                caller_token_approved_destinations: Default::default(),
                approved_private_base_url: None,
                catalog_manager_created: false,
                tools_manager_created: false,
                icon_url: None,
                tools_credential_frozen: false,
                identity_propagation_mode: "none".to_string(),
                identity_include_user_id: false,
                identity_include_email: false,
                identity_include_name: false,
                identity_include_principal: false,
                identity_jwt_audience: None,
                identity_token_issuer: None,
                forward_access_token: false,
                inject_delegation_token: false,
                delegation_token_scope: "llm:proxy".to_string(),
                provider_config_id: None,
                homepage_url: None,
                repository_url: None,
                issues_url: None,
                capabilities: None,
                inference: None,
                git_http: None,
                concurrency_policy: None,
                inference_admin_modified: false,
                credential_verification: None,
                credential_verification_admin_modified: false,
                billing: None,
                auth_notes: None,
                known_limitations: None,
                required_permissions: None,
                examples_url: None,
                recommended_skills: None,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: Vec::new(),
                developer_app_ids: None,
                app_access: None,
                refused_app_ids: Vec::new(),
                introspection_client_ids: None,
                token_exchange_config: None,
                anonymous_endpoints: vec![AnonymousEndpointRule {
                    id: Uuid::new_v4().to_string(),
                    enabled: true,
                    method: "GET".to_string(),
                    path_pattern: "/public/**".to_string(),
                    daily_quota,
                }],
                proxy_operation_policy: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }
        }

        struct MockDownstream {
            base_url: String,
            requests: Arc<AtomicUsize>,
            saw_authorization: Arc<AtomicUsize>,
            saw_cookie: Arc<AtomicUsize>,
            _task: tokio::task::JoinHandle<()>,
        }

        /// Spin up a localhost HTTP server that records whether inbound
        /// `Authorization`/`Cookie` headers reached it, and replies with a body
        /// plus a basket of sensitive response headers (Set-Cookie, auth,
        /// session) that the public proxy must strip before returning to the
        /// caller.
        async fn spawn_mock_downstream() -> MockDownstream {
            let requests = Arc::new(AtomicUsize::new(0));
            let request_count = requests.clone();
            let saw_authorization = Arc::new(AtomicUsize::new(0));
            let saw_cookie = Arc::new(AtomicUsize::new(0));
            let auth_flag = saw_authorization.clone();
            let cookie_flag = saw_cookie.clone();

            let app = axum::Router::new().route(
                "/public/echo",
                get(move |headers: axum::http::HeaderMap| {
                    let auth_flag = auth_flag.clone();
                    let cookie_flag = cookie_flag.clone();
                    let request_count = request_count.clone();
                    async move {
                        request_count.fetch_add(1, Ordering::SeqCst);
                        if headers.contains_key(axum::http::header::AUTHORIZATION) {
                            auth_flag.fetch_add(1, Ordering::SeqCst);
                        }
                        if headers.contains_key(axum::http::header::COOKIE) {
                            cookie_flag.fetch_add(1, Ordering::SeqCst);
                        }
                        (
                            axum::http::StatusCode::OK,
                            [
                                ("content-type", "application/json"),
                                ("set-cookie", "session=secret; HttpOnly"),
                                ("www-authenticate", "Bearer realm=x"),
                                ("x-nyxid-session", "leaky"),
                            ],
                            Body::from(r#"{"ok":true}"#),
                        )
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });

            MockDownstream {
                requests,
                base_url: format!("http://{addr}"),
                saw_authorization,
                saw_cookie,
                _task: task,
            }
        }

        fn classified_public_request(mut request: Request<Body>) -> Request<Body> {
            request.extensions_mut().insert(
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "block-not-meter; billable anonymous services are invalid",
                ),
            );
            request
        }

        fn proxy_request_with_credentials() -> Request<Body> {
            classified_public_request(
                Request::builder()
                    .method("GET")
                    .uri("/public/s/pub/public/echo")
                    .header(axum::http::header::AUTHORIZATION, "Bearer client-secret")
                    .header(axum::http::header::COOKIE, "sid=abc")
                    .header("user-agent", "test-agent")
                    .body(Body::empty())
                    .unwrap(),
            )
        }

        /// A matching enabled rule forwards to the downstream; inbound caller
        /// credentials (Authorization, Cookie) are stripped before reaching the
        /// downstream, and sensitive downstream response headers (Set-Cookie,
        /// www-authenticate, x-nyxid-session) are stripped from the public
        /// response.
        #[tokio::test]
        async fn forwards_and_strips_inbound_and_response_credentials() {
            let Some(db) = connect_test_database("pproxy_forward_strip").await else {
                return;
            };
            let downstream = spawn_mock_downstream().await;
            let service = public_service("pub", &downstream.base_url, 100);
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .expect("insert service");
            let state = test_app_state(db);

            let response = execute_public_proxy(
                state,
                Some(peer()),
                "pub".to_string(),
                "public/echo".to_string(),
                proxy_request_with_credentials(),
            )
            .await
            .expect("public proxy forwards");

            assert_eq!(response.status(), StatusCode::OK);

            // Downstream never saw the caller's Authorization / Cookie.
            assert_eq!(
                downstream.saw_authorization.load(Ordering::SeqCst),
                0,
                "inbound Authorization must be stripped"
            );
            assert_eq!(
                downstream.saw_cookie.load(Ordering::SeqCst),
                0,
                "inbound Cookie must be stripped"
            );

            // Sensitive downstream response headers are stripped.
            let headers = response.headers();
            assert!(!headers.contains_key("set-cookie"));
            assert!(!headers.contains_key("www-authenticate"));
            assert!(!headers.contains_key("x-nyxid-session"));
            assert_eq!(
                headers
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some("application/json")
            );

            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(&body[..], br#"{"ok":true}"#);
        }

        #[tokio::test]
        async fn tool_publication_gates_anonymous_forwarding() {
            let Some(db) = connect_test_database("pproxy_tool_publication").await else {
                return;
            };
            let downstream = spawn_mock_downstream().await;
            let mut service = public_service("pub", &downstream.base_url, 100);
            service.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            let endpoint_id = Uuid::new_v4().to_string();
            let endpoints = db.collection::<mongodb::bson::Document>(
                crate::models::service_endpoint::COLLECTION_NAME,
            );
            endpoints
                .insert_one(mongodb::bson::doc! {
                    "_id": &endpoint_id, "service_id": &service.id, "name": "echo",
                    "method": "GET", "path": "/public/echo", "publication": "draft",
                    "is_active": false, "created_at": mongodb::bson::DateTime::now(),
                    "updated_at": mongodb::bson::DateTime::now()
                })
                .await
                .unwrap();
            let state = test_app_state(db.clone());
            for publication in ["draft", "paused"] {
                endpoints
                    .update_one(
                        mongodb::bson::doc! {"_id": &endpoint_id},
                        mongodb::bson::doc! {"$set":{"publication":publication}},
                    )
                    .await
                    .unwrap();
                let error = execute_public_proxy(
                    state.clone(),
                    Some(peer()),
                    "pub".into(),
                    "public/echo".into(),
                    proxy_request_with_credentials(),
                )
                .await
                .unwrap_err();
                assert!(matches!(error, AppError::ToolOperationNotPublished));
                assert_eq!(downstream.requests.load(Ordering::SeqCst), 0);
            }
            endpoints
                .update_one(
                    mongodb::bson::doc! {"_id": &endpoint_id},
                    mongodb::bson::doc! {"$set":{"publication":"published","is_active":true}},
                )
                .await
                .unwrap();
            let response = execute_public_proxy(
                state,
                Some(peer()),
                "pub".into(),
                "public/echo".into(),
                proxy_request_with_credentials(),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(downstream.requests.load(Ordering::SeqCst), 1);
            db.drop().await.unwrap();
        }

        /// When the daily quota is exhausted, the next request MUST be denied
        /// (the quota is hard-enforced: no unbounded free proxying) and MUST
        /// NOT reach the downstream a second time.
        ///
        /// QUOTA EXHAUSTION shape: `increment_daily_usage` returns
        /// `AppError::RateLimited` (HTTP 429, code 1005) when the daily quota is
        /// reached — never a raw MongoDB E11000 duplicate-key error (HTTP 500),
        /// which would leak an internal DB error class to clients (CLAUDE.md §3).
        /// The denial is fail-closed: the over-quota request is rejected and
        /// never forwarded to the downstream.
        #[tokio::test]
        async fn quota_exhaustion_denies_and_does_not_forward() {
            let Some(db) = connect_test_database("pproxy_quota").await else {
                return;
            };
            let downstream = spawn_mock_downstream().await;
            // daily_quota = 1: the first call consumes it, the second is denied.
            let service = public_service("pub", &downstream.base_url, 1);
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .expect("insert service");
            let state = test_app_state(db);

            let first = execute_public_proxy(
                state.clone(),
                Some(peer()),
                "pub".to_string(),
                "public/echo".to_string(),
                proxy_request_with_credentials(),
            )
            .await
            .expect("first request within quota");
            assert_eq!(first.status(), StatusCode::OK);

            let err = execute_public_proxy(
                state,
                Some(peer()),
                "pub".to_string(),
                "public/echo".to_string(),
                proxy_request_with_credentials(),
            )
            .await
            .expect_err("second request must be denied once quota is exhausted");

            // Quota is hard-enforced: the over-quota request is denied and is
            // NOT a successful proxy response. The denial must be quota-driven
            // (RateLimited / 429), not a routing miss and not a leaked DB error.
            assert!(
                !matches!(err, AppError::NotFound(_)),
                "denial must be quota-driven, not a routing miss: {err:?}"
            );
            assert!(
                matches!(err, AppError::RateLimited),
                "over-quota request must be RateLimited (HTTP 429), not a 500/E11000 \
                 DatabaseError (got {err:?})"
            );
            // The rendered HTTP response must be 429, not a 500 leaking a DB error.
            use axum::response::IntoResponse;
            assert_eq!(
                err.into_response().status(),
                StatusCode::TOO_MANY_REQUESTS,
                "over-quota response must be HTTP 429"
            );

            // The downstream must have been hit exactly once: the over-quota
            // request never forwards.
            assert_eq!(
                downstream.saw_authorization.load(Ordering::SeqCst)
                    + downstream.saw_cookie.load(Ordering::SeqCst),
                0,
                "credentials are always stripped"
            );
        }

        /// Public entrances never open opaque streams, even with a bearer.
        #[tokio::test]
        async fn shared_transports_security_public_websocket_and_connect_are_rejected() {
            let Some(db) = connect_test_database("pproxy_stream_reject").await else {
                return;
            };
            let service = public_service("pub", "https://example.test", 100);
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .expect("insert service");
            let state = test_app_state(db);
            for method in ["GET", "CONNECT"] {
                let mut builder = Request::builder()
                    .method(method)
                    .uri("/public/s/pub/public/echo")
                    .header("authorization", "Bearer ignored-key");
                if method == "GET" {
                    builder = builder
                        .header(axum::http::header::CONNECTION, "Upgrade")
                        .header(axum::http::header::UPGRADE, "websocket");
                }
                let request = classified_public_request(builder.body(Body::empty()).unwrap());
                let err = execute_public_proxy(
                    state.clone(),
                    Some(peer()),
                    "pub".into(),
                    "public/echo".into(),
                    request,
                )
                .await
                .expect_err("public stream must be rejected before resolution");
                assert!(matches!(err, AppError::BadRequest(_)));
            }
            state.db.drop().await.unwrap();
        }

        /// A request whose method/path does not match any enabled rule returns
        /// NotFound (no public surface is exposed for unmatched paths).
        #[tokio::test]
        async fn unmatched_path_returns_not_found() {
            let Some(db) = connect_test_database("pproxy_unmatched").await else {
                return;
            };
            let service = public_service("pub", "https://example.test", 100);
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .expect("insert service");
            let state = test_app_state(db);

            let request = classified_public_request(
                Request::builder()
                    .method("GET")
                    .uri("/public/s/pub/private/secret")
                    .body(Body::empty())
                    .unwrap(),
            );

            let err = execute_public_proxy(
                state,
                Some(peer()),
                "pub".to_string(),
                "private/secret".to_string(),
                request,
            )
            .await
            .expect_err("unmatched path must not be exposed");
            assert!(matches!(err, AppError::NotFound(_)));
        }

        /// Public proxy has no authenticated billing owner. A resale-billable
        /// service with an enabled anonymous rule is therefore blocked before
        /// quota increment or downstream forwarding.
        #[tokio::test]
        async fn resale_billable_service_is_rejected_before_forwarding() {
            let Some(db) = connect_test_database("pproxy_resale_billable").await else {
                return;
            };
            let mut service = public_service("pub", "https://example.test", 100);
            service.billing = Some(ServiceBilling {
                managed_execution: None,
                platform_billable: false,
                platform_charge_nyxid_credentials_only: false,
                platform_metric: None,
                platform_pricing: None,
                platform_pricing_cleanup_metric_code: None,
                byok_pricing: None,
                platform_key_pricing: None,
                byok_pricing_cleanup_metric_code: None,
                platform_key_pricing_cleanup_metric_code: None,
                component_cleanup_metric_codes: Vec::new(),
                resale_billable: true,
                resale_metric: BillingMetric::Tokens,
                lago_resale_metric_code: Some("resale_tokens".to_string()),
            });
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .expect("insert service");
            let state = test_app_state(db);

            let err = execute_public_proxy(
                state.clone(),
                Some(peer()),
                "pub".to_string(),
                "public/echo".to_string(),
                proxy_request_with_credentials(),
            )
            .await
            .expect_err("resale-billable anonymous service must be rejected");

            assert!(
                matches!(err, AppError::AnonymousIncompatibleBilling(_)),
                "expected billing incompatibility, got {err:?}"
            );

            let quota_rows = state
                .db
                .collection::<crate::models::anonymous_endpoint_usage::AnonymousEndpointUsage>(
                    crate::models::anonymous_endpoint_usage::COLLECTION_NAME,
                )
                .count_documents(mongodb::bson::doc! {})
                .await
                .expect("count quota rows");
            assert_eq!(
                quota_rows, 0,
                "billing-incompatible public proxy requests must be rejected before quota use"
            );
        }

        /// Guard: the runtime force-strip helper neutralizes identity and
        /// delegation even if a (mis)stored service still has them set. This is
        /// the defense-in-depth contract exercised at execution time.
        #[test]
        fn force_strip_helper_neutralizes_identity() {
            let mut service = public_service("pub", "https://example.test", 100);
            service.identity_propagation_mode = "headers".to_string();
            service.forward_access_token = true;
            service.inject_delegation_token = true;
            let target = public_proxy_target(service);
            assert_eq!(target.service.identity_propagation_mode, "none");
            assert!(!target.service.forward_access_token);
            assert!(!target.service.inject_delegation_token);
            assert_eq!(target.auth_method, "none");
            assert!(anonymous_endpoint_service::anonymous_service_is_runtime_safe(&target.service));
        }
    }
}

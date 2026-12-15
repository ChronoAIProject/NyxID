use super::*;
use crate::mw::security_headers::with_response_headers;
use crate::test_utils::connect_transaction_test_database;
use axum::extract::ConnectInfo;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

const PUBLIC: &str = "public, max-age=31536000, immutable";
const PRIVATE: &str = "private, max-age=31536000, immutable";

fn router(state: AppState) -> Router {
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    with_response_headers(public.merge(private).with_state(state)).layer(axum::Extension(
        ConnectInfo::<std::net::SocketAddr>("127.0.0.1:12345".parse().unwrap()),
    ))
}

async fn caller(state: &AppState) -> (String, String) {
    let owner = Uuid::new_v4().to_string();
    state
        .db
        .collection(USERS)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    crate::test_utils::set_test_approval_preference(&state.db, &owner, false).await;
    let key = crate::services::key_service::create_api_key(
        &state.db,
        &owner,
        "response headers",
        "proxy",
        None,
        None,
        Some(&[]),
        Some(&[]),
        Some(true),
        Some(true),
        Some(true),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    (owner, key.full_key)
}

fn assert_cache(response: &Response, expected: &str) {
    let headers = response.headers();
    for (name, value) in [
        ("cache-control", expected),
        ("cdn-cache-control", "no-store"),
        ("cloudflare-cdn-cache-control", "no-store"),
    ] {
        assert_eq!(headers.get_all(name).iter().count(), 1, "{name}");
        assert_eq!(headers[name], value, "{name}");
    }
    assert!(!headers.contains_key("surrogate-control"));
}

async fn proxy_cache(via_node: bool) {
    let db = connect_transaction_test_database("proxy_cache").await;
    let state = test_app_state(db.clone());
    let (owner, key) = caller(&state).await;
    let downstream = MockServer::start().await;
    let service = insert_user_service(&db, &owner, "static", &downstream.uri(), None).await;
    let cases = [
        ("index.js", 200, "application/javascript", "script"),
        ("events", 200, "text/event-stream", "data: ready\n\n"),
        ("unchanged", 304, "text/plain", ""),
        ("missing", 404, "text/plain", "missing"),
        ("range", 206, "application/octet-stream", "abc"),
    ];
    for (file, status, content_type, body) in cases {
        let mut template = ResponseTemplate::new(status)
            .set_body_bytes(body.as_bytes())
            .insert_header("content-type", content_type)
            .insert_header("cache-control", PUBLIC)
            .insert_header("etag", "\"v1\"")
            .insert_header("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT")
            .insert_header("vary", "Accept-Encoding");
        if status == 206 {
            template = template
                .insert_header("content-range", "bytes 0-2/10")
                .insert_header("accept-ranges", "bytes");
        }
        Mock::given(path(format!("/assets/{file}")))
            .respond_with(template)
            .expect(1)
            .mount(&downstream)
            .await;
    }
    let executor = if via_node {
        let node = insert_online_node(&state, &owner, "cache-node").await;
        db.collection::<UserService>(USER_SERVICES)
            .update_one(doc! {"_id":&service.id}, doc! {"$set":{"node_id":&node.id}})
            .await
            .unwrap();
        let credentials =
            nyxid_node_proxy_test::no_auth_credentials(&service.slug, &downstream.uri()).unwrap();
        Some(
            start_node_executor_with_credentials(
                state.clone(),
                &node,
                credentials,
                cases.len(),
                None,
            )
            .await,
        )
    } else {
        None
    };
    let app = router(state);
    for (file, status, _, body) in cases {
        let mut request =
            Request::get(format!("/api/v1/proxy/s/static/assets/{file}")).header("x-api-key", &key);
        if status == 206 {
            request = request.header("range", "bytes=0-2");
        } else if status == 304 {
            request = request.header("if-none-match", "\"v1\"");
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{file}");
        assert_cache(&response, PRIVATE);
        let headers = response.headers();
        assert_eq!(headers["etag"], "\"v1\"");
        assert_eq!(headers["last-modified"], "Wed, 21 Oct 2015 07:28:00 GMT");
        assert_eq!(headers["vary"], "Accept-Encoding");
        if status == 206 {
            assert_eq!(headers["content-range"], "bytes 0-2/10");
            assert_eq!(headers["accept-ranges"], "bytes");
        }
        if file == "events" {
            assert_eq!(headers["x-accel-buffering"], "no");
        }
        assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap(), body);
    }
    if let Some((executor, server)) = executor {
        executor.await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn direct_proxy_cache_headers() {
    proxy_cache(false).await;
}

#[tokio::test]
async fn node_proxy_cache_headers() {
    proxy_cache(true).await;
}

#[tokio::test]
async fn public_proxy_and_llm_cache_headers() {
    use crate::models::downstream_service::{AnonymousEndpointRule, DownstreamService};
    let db = connect_transaction_test_database("public_llm_cache").await;
    let state = test_app_state(db.clone());
    let (owner, key) = caller(&state).await;
    let downstream = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("cache-control", PUBLIC)
                .set_body_json(serde_json::json!({"ok":true})),
        )
        .mount(&downstream)
        .await;
    let provider = Uuid::new_v4().to_string();
    db.collection::<bson::Document>("provider_configs").insert_one(doc! {
        "_id": &provider, "slug":"openai", "name":"OpenAI", "provider_type":"api_key",
        "is_active":true, "created_by":"system", "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now(),
    }).await.unwrap();
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "llm-cache".into();
    catalog.base_url = downstream.uri();
    catalog.provider_config_id = Some(provider);
    catalog.anonymous_endpoints = vec![AnonymousEndpointRule {
        id: Uuid::new_v4().to_string(),
        enabled: true,
        method: "GET".into(),
        path_pattern: "/index.js".into(),
        daily_quota: 100,
    }];
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    insert_user_service(&db, &owner, "model", &downstream.uri(), Some(&catalog.id)).await;
    let app = router(state);
    let response = app
        .clone()
        .oneshot(
            Request::get("/public/s/llm-cache/index.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_cache(&response, PRIVATE);

    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/proxy/{}/index.js", catalog.id))
                .header("x-api-key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_cache(&response, PRIVATE);

    for route in ["openai", "gateway"] {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/api/v1/llm/{route}/v1/chat/completions"))
                    .header("content-type", "application/json")
                    .header("x-api-key", &key)
                    .body(Body::from(r#"{"model":"gpt-4o","messages":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{route}");
        assert_cache(&response, PRIVATE);
    }
}

#[tokio::test]
async fn authored_public_cache_headers() {
    let db = connect_transaction_test_database("public_cache").await;
    db.collection::<bson::Document>("downstream_services")
        .insert_one(
            doc! {"slug":"ornn-api", "is_active":true, "base_url":"https://catalog.example.test"},
        )
        .await
        .unwrap();
    let id = crate::services::catalog_icon_service::store(&db,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M0 0h24v24z"/></svg>"#,
    ).await.unwrap();
    let mut state = test_app_state(db);
    state.config.apns_team_id = Some("TEAM123".into());
    state.config.apns_topic = Some("fun.chrono-ai.nyxid".into());
    state.config.android_app_package = Some("fun.chronoai.nyxid".into());
    state.config.android_app_sha256_cert_fingerprints = vec![["AB"; 32].join(":")];
    let app = router(state);
    for (url, policy) in [
        (format!("/catalog-icons/{id}"), PUBLIC),
        ("/favicon.ico".into(), "public, max-age=86400"),
        (
            "/.well-known/apple-app-site-association".into(),
            "public, max-age=300",
        ),
        ("/.well-known/assetlinks.json".into(), "public, max-age=300"),
        (
            "/api/v1/public/skill-templates".into(),
            "public, max-age=60",
        ),
    ] {
        let response = app
            .clone()
            .oneshot(Request::get(&url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{url}");
        assert_eq!(response.headers()["cache-control"], policy, "{url}");
        assert!(!response.headers().contains_key("cdn-cache-control"));
        assert!(
            !response
                .headers()
                .contains_key("cloudflare-cdn-cache-control")
        );
    }
}

#[tokio::test]
async fn cache_headers_combine_fields_and_replace_downstream_overrides() {
    let app = with_response_headers(Router::new().route(
        "/",
        get(|| async {
            Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header(
                    "cache-control",
                    r#"Public, no-cache="a, public, b", s-MaxAge = 60"#,
                )
                .header("cache-control", "Proxy-Revalidate, must-revalidate")
                .header("cdn-cache-control", "public")
                .header("cdn-cache-control", "max-age=60")
                .header("cloudflare-cdn-cache-control", "public")
                .header("surrogate-control", "max-age=60")
                .header("content-encoding", "gzip")
                .body(Body::empty())
                .unwrap()
        }),
    ));
    let response = app.oneshot(Request::new(Body::empty())).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(response.headers()["content-encoding"], "gzip");
    assert_cache(
        &response,
        r#"private, no-cache="a, public, b", must-revalidate"#,
    );
}

#[tokio::test]
async fn cache_headers_respect_storage_directives() {
    for (input, expected) in [
        (None, "no-store, no-cache, must-revalidate"),
        (Some("public, no-store, s-maxage=10"), "no-store"),
        (Some("No-Store"), "No-Store"),
        (Some("private, max-age=60"), "private, max-age=60"),
        (Some(r#"private="x-name", max-age=4"#), "private, max-age=4"),
        (Some("public"), "private"),
        (
            Some(r#"custom="a\", public, b", s-maxage=10"#),
            r#"private, custom="a\", public, b""#,
        ),
        (
            Some("public, invalid=\""),
            "no-store, no-cache, must-revalidate",
        ),
        (
            Some("no-cache, no-transform"),
            "private, no-cache, no-transform",
        ),
    ] {
        let app = with_response_headers(Router::new().route(
            "/",
            get(move || async move {
                let mut response = Response::new(Body::empty());
                if let Some(value) = input {
                    response
                        .headers_mut()
                        .insert("cache-control", HeaderValue::from_static(value));
                }
                response
            }),
        ));
        assert_cache(
            &app.oneshot(Request::new(Body::empty())).await.unwrap(),
            expected,
        );
    }
}

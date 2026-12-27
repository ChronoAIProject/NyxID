use super::*;
use crate::services::api_docs_service::fetch_mcp_spec;
use crate::services::proxy_destination::http::with_test_pools;
use futures::TryStreamExt;
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path_regex};

struct Offline;
impl reqwest::dns::Resolve for Offline {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        panic!("only the local fixture is reachable")
    }
}

async fn mount(f: &Fixture, index: usize, catalog: &str, path: Option<&str>) -> String {
    let slug = format!("service{index}");
    let id = format!("49768b83-197c-46e1-afce-{index:012}");
    let url = path.map(|p| format!("http://spec.test/{p}/{index}"));
    f.state
        .db
        .collection::<UserEndpoint>(ENDPOINTS)
        .insert_one(test_user_endpoint(
            &id,
            &f.owner,
            &slug,
            "https://example.test",
            url.as_deref(),
            Some(catalog),
        ))
        .await
        .unwrap();
    let service = test_user_service(
        &format!("b285a870-dc08-444d-bfa1-{index:012}"),
        &f.owner,
        &slug,
        &id,
        Some(catalog),
        None,
    );
    f.state
        .db
        .collection::<UserService>(SERVICES)
        .insert_one(&service)
        .await
        .unwrap();
    id
}

async fn rpc(app: &Router, headers: &HeaderMap, method: &str) -> bytes::Bytes {
    let mut request = Request::post("/mcp");
    *request.headers_mut().unwrap() = headers.clone();
    let mut body = json!({"jsonrpc":"2.0","id":1,"method":method});
    if method == "tools/call" {
        body["params"] = json!({"name":"nyx__list_connected_services","arguments":{}});
    }
    let response = app
        .clone()
        .oneshot(
            request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap()
}

fn spec(count: usize) -> Value {
    let fields: serde_json::Map<_,_> = (0..80).map(|i| (format!("field{i}"), json!({
        "type":"string", "description":"An optional record attribute returned when the caller requests the expanded representation.",
        "example": format!("attribute-{i}")
    }))).collect();
    let paths: serde_json::Map<_,_> = (0..count).map(|i| (format!("/records/{i}"), json!({"get":{
        "operationId":format!("get_record_{i}"),"summary":format!("Look up record {i}"),
        "parameters":[{"name":"limit","in":"query","schema":{"type":"integer","minimum":1,"maximum":100}}],
        "responses":{"200":{"description":"OK","content":{"application/json":{"schema":{"type":"object","properties":fields}}}}}
    }}))).collect();
    json!({"openapi":"3.0.3","info":{"title":"Records","version":"1.0"},"paths":paths})
}

async fn catalog(f: &Fixture) -> String {
    let mut template = test_auto_connected_catalog_service();
    template.id = "95ed58ae-ac4c-476c-974e-490dadd6f785".into();
    template.requires_user_credential = true;
    f.state
        .db
        .collection::<DownstreamService>(CATALOG)
        .insert_one(&template)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(OPERATIONS)
        .insert_one(doc! {
            "_id": "444d03a9-33b2-4b89-a089-9b2715120d17", "service_id": &template.id,
            "name":"template_op","method":"GET","path":"/template",
            "is_active":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),
        })
        .await
        .unwrap();
    template.id
}

async fn local_specs(server: &MockServer, count: usize, work: impl Future<Output = ()>) {
    crate::services::api_docs_service::configure_public_spec_cache(
        &crate::test_utils::test_app_config(),
    );
    let body = serde_json::to_vec(&spec(count)).unwrap();
    eprintln!("spec bytes={}", body.len());
    Mock::given(path_regex("^/large/"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(server)
        .await;
    Mock::given(path_regex("^/missing/"))
        .respond_with(ResponseTemplate::new(503))
        .mount(server)
        .await;
    let builds = Arc::new(AtomicUsize::new(0));
    let calls = builds.clone();
    let addr = *server.address();
    with_test_pools(
        Arc::new(Offline),
        Arc::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            reqwest::Client::builder()
                .no_proxy()
                .resolve("spec.test", addr)
        }),
        work,
    )
    .await;
    assert_eq!(builds.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn mounted_tools_list_preserves_bytes_and_live_authority() {
    let Some(f) = Fixture::new("mounted_tools_list").await else {
        return;
    };
    let _guard = SpecCacheTestGuard::acquire();
    let template = catalog(&f).await;
    let endpoint = mount(&f, 0, &template, Some("large")).await;
    mount(&f, 1, &template, Some("missing")).await;
    let key = f.key("proxy", None, true, true, None).await;
    let headers = key_headers(&key.full_key);
    let app = router(&f.state);
    let server = MockServer::start().await;
    local_specs(&server, 2, async {
        let cold = rpc(&app, &headers, "tools/list").await;
        eprintln!(
            "fixture response SHA-256 {}",
            hex::encode(Sha256::digest(&cold))
        );
        let text = std::str::from_utf8(&cold).unwrap();
        assert!(text.contains("service0__get_record_0"));
        assert!(text.contains("service1__template_op"));
        assert!(!text.contains("service0__template_op"));
        let warm = rpc(&app, &headers, "tools/list").await;
        assert!(cold == warm);
        let url = "http://spec.test/large/0";
        assert!(text.contains("service0__get_record_1"));
        cache_test_spec(url, Some(&f.owner), spec(1));
        let replaced = rpc(&app, &headers, "tools/list").await;
        let text = std::str::from_utf8(&replaced).unwrap();
        assert!(text.contains("service0__get_record_0"));
        assert!(!text.contains("service0__get_record_1"));
        f.state
            .db
            .collection::<Document>(SERVICES)
            .update_one(
                doc! {"endpoint_id":endpoint},
                doc! {"$set":{"is_active":false}},
            )
            .await
            .unwrap();
        let changed = rpc(&app, &headers, "tools/list").await;
        let text = std::str::from_utf8(&changed).unwrap();
        assert!(!text.contains("service0__"));
        assert!(text.contains("service1__template_op"));
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    })
    .await;
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn mounted_spec_failures_coalesce_per_owner_and_expire() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    local_specs(&server, 1, async {
        let url = "http://spec.test/missing/1";
        let failed = async |owner, url| fetch_mcp_spec(url, owner).await.is_err();
        let (a, b) = tokio::join!(failed("a", url), failed("a", url));
        assert!(a && b);
        assert!(failed("b", url).await);
        assert!(failed("a", "http://spec.test/missing/1?version=2").await);
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
        server.reset().await;
        Mock::given(path_regex("^/missing/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(spec(1)))
            .mount(&server)
            .await;
        // A documentation read can recover one owner's mount early.
        let docs = crate::services::api_docs_service::fetch_spec_json_scoped(url, "b")
            .await
            .unwrap();
        assert!(Arc::ptr_eq(
            &docs,
            &fetch_mcp_spec(url, "b").await.unwrap().value
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(59)).await;
        assert!(failed("a", url).await);
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        tokio::time::resume();
        let (a, b) = tokio::join!(fetch_mcp_spec(url, "a"), fetch_mcp_spec(url, "a"));
        assert!(Arc::ptr_eq(&a.unwrap().value, &b.unwrap().value));
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    })
    .await;
}

#[cfg(unix)]
fn cpu_ms() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes to a valid, exclusively borrowed timespec.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) },
        0
    );
    ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "local MCP load timing with MongoDB and a loopback HTTP fixture"]
async fn mounted_tool_load_timing() {
    let f = Fixture::new("mounted_tool_load_timing").await.unwrap();
    let _guard = SpecCacheTestGuard::acquire();
    let template = catalog(&f).await;
    for i in 0..20 {
        mount(&f, i, &template, None).await;
    }
    let key = f.key("proxy", None, true, true, None).await;
    let headers = key_headers(&key.full_key);
    let app = router(&f.state);
    let auth = authenticate_mcp(&f.state, &headers, false).await.unwrap();
    let load = || {
        mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.owner,
            mcp_node_scope(&auth),
            mcp_service_scope(&auth),
        )
    };
    let server = MockServer::start().await;
    local_specs(&server, 180, async {
        macro_rules! time {
            ($name:literal, $n:expr, $expr:expr) => {{
                let wall = std::time::Instant::now();
                let cpu = cpu_ms();
                for _ in 0..$n {
                    drop(std::hint::black_box($expr));
                }
                eprintln!(
                    "{} mean cpu={:.3} wall={:.3} ms n={}",
                    $name,
                    (cpu_ms() - cpu) / $n as f64,
                    wall.elapsed().as_secs_f64() * 1e3 / $n as f64,
                    $n
                );
            }};
        }
        let endpoints: Vec<_> = f
            .state
            .db
            .collection::<UserEndpoint>(ENDPOINTS)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(load().await.unwrap().services.len(), 20);
        time!("template catalog", 8, load().await.unwrap());
        for (i, ep) in endpoints.iter().take(7).enumerate() {
            let path = if i < 4 { "missing" } else { "large" };
            f.state
                .db
                .collection::<Document>(ENDPOINTS)
                .update_one(
                    doc! {"_id": &ep.id},
                    doc! {"$set":{"openapi_spec_url":format!("http://spec.test/{path}/{i}")}},
                )
                .await
                .unwrap();
            if i == 3 {
                time!("4 failures cold", 1, load().await.unwrap());
                time!("4 failures warm", 8, load().await.unwrap());
            }
        }
        time!("mixed cold", 1, load().await.unwrap());
        time!("mixed warm", 8, load().await.unwrap());
        let url = "http://spec.test/large/4";
        time!(
            "one JSON cache lookup",
            100,
            crate::services::api_docs_service::fetch_spec_json_scoped(url, &f.owner)
                .await
                .unwrap()
        );
        let spec = crate::services::api_docs_service::fetch_spec_json_scoped(url, &f.owner)
            .await
            .unwrap();
        time!(
            "one direct parse",
            8,
            crate::services::openapi_parser::parse_openapi_spec_for_url(&spec, url).unwrap()
        );
        let services = load().await.unwrap().services;
        assert_eq!(services.len(), 20);
        let n: usize = services.iter().map(|s| s.endpoints.len()).sum();
        eprintln!("operations={n}");
        assert!(n > 20);
        time!(
            "definitions",
            8,
            mcp_service::generate_tool_definitions(&services, None)
        );
        let bytes = rpc(&app, &headers, "tools/list").await;
        let list: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(list["result"]["tools"].as_array().unwrap().len() >= n);
        eprintln!("tools/list bytes={}", bytes.len());
        time!("serialization", 8, serde_json::to_vec(&list).unwrap());
        time!("tools/list", 8, rpc(&app, &headers, "tools/list").await);
        let call: Value = serde_json::from_slice(&rpc(&app, &headers, "tools/call").await).unwrap();
        assert!(call["result"]["content"].is_array() && call["result"]["isError"] != true);
        time!("tools/call", 8, rpc(&app, &headers, "tools/call").await);
        eprintln!(
            "spec requests={}",
            server.received_requests().await.unwrap().len()
        );
    })
    .await;
    f.state.db.drop().await.unwrap();
}

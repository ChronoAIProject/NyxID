//! The hosted GitHub overlay through startup sync, chat discovery and MCP dispatch.
use super::*;
use crate::models::assistant_settings::AccessMode;
use crate::services::{agent_operation_scope_service as scopes, catalog_spec_sync};
use crate::test_utils;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

const GET: &str = "personal__get_ref";
const CREATE: &str = "personal__create_ref";
const COMMIT: &str = "personal__create_or_update_file";
const PR: &str = "personal__create_pull_request";

async fn connection(f: &Fixture, slug: &str, server: &MockServer) -> (String, String) {
    let db = &f.state.db;
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = uuid::Uuid::new_v4().to_string();
    catalog.created_by = "system".into();
    catalog.slug = slug.into();
    catalog.base_url = server.uri();
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let service = connected(db, &f.owner, "personal", &server.uri()).await;
    db.collection::<bson::Document>("user_services")
        .update_one(
            doc! {"_id":&service},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    (catalog.id, service)
}

async fn github(slug: &str) -> (Fixture, MockServer, McpAuthContext) {
    let f = Box::pin(orchestrator_fixture("github_ops")).await;
    let server = MockServer::start().await;
    connection(&f, slug, &server).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(
        &f.state.db,
    ))
    .await
    .unwrap();
    set_access_mode(&f, AccessMode::Autopilot).await;
    let auth = authenticate(&f).await;
    (f, server, auth)
}

fn repo(mut args: Value) -> Value {
    args["owner"] = json!("octo");
    args["repo"] = json!("example");
    args
}

async fn error_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["result"]["isError"], true, "{body}");
    body["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn github_branch_commit_and_pr_use_the_selected_connection_in_order() {
    let (f, server, auth) = Box::pin(github("api-github")).await;
    let refs = AtomicUsize::new(0);
    Mock::given(any())
        .respond_with(move |req: &wiremock::Request| {
            let (status, body) = match req.url.path() {
                "/repos/octo/example/git/ref/heads/feature/x" => {
                    (200, json!({"object":{"sha":"base-sha"}}))
                }
                "/repos/octo/example/git/refs" if refs.fetch_add(1, Ordering::SeqCst) == 0 => {
                    (201, json!({"ref":"refs/heads/topic/y"}))
                }
                "/repos/octo/example/git/refs" => {
                    (422, json!({"message":"Reference already exists"}))
                }
                "/repos/octo/example/contents/src/a%20b/file.ts" => {
                    (200, json!({"commit":{"sha":"new-sha"}}))
                }
                "/repos/octo/example/pulls" => {
                    (201, json!({"html_url":"https://example.test/pull/7"}))
                }
                _ => (404, json!({})),
            };
            ResponseTemplate::new(status).set_body_json(body)
        })
        .mount(&server)
        .await;

    let base = result(
        call(&f, &auth, GET, repo(json!({"ref":"heads/feature/x"}))).await,
        false,
    )
    .await;
    let branch = json!({"ref":"refs/heads/topic/y","sha":base["object"]["sha"]});
    let created = result(call(&f, &auth, CREATE, repo(branch.clone())).await, false).await;
    assert_eq!(created["ref"], branch["ref"]);
    let file =
        json!({"branch":"topic/y","message":"Change file","content":"YWJj","sha":"old-blob"});
    let mut write = repo(file.clone());
    write["path"] = json!("src/a b/file.ts");
    let committed = result(call(&f, &auth, COMMIT, write).await, false).await;
    assert_eq!(committed["commit"]["sha"], "new-sha");
    let pr = json!({"title":"Update","head":"topic/y","base":"feature/x"});
    let opened = result(call(&f, &auth, PR, repo(pr.clone())).await, false).await;
    assert_eq!(opened["html_url"], "https://example.test/pull/7");
    let duplicate = error_text(call(&f, &auth, CREATE, repo(branch.clone())).await).await;
    assert!(
        duplicate.contains("422") && duplicate.contains("Reference already exists"),
        "{duplicate}"
    );

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 5);
    for (request, (verb, path, body)) in requests.iter().zip([
        ("GET", "git/ref/heads/feature/x", None),
        ("POST", "git/refs", Some(&branch)),
        ("PUT", "contents/src/a%20b/file.ts", Some(&file)),
        ("POST", "pulls", Some(&pr)),
        ("POST", "git/refs", Some(&branch)),
    ]) {
        assert_eq!(request.method.as_str(), verb);
        assert_eq!(request.url.path(), format!("/repos/octo/example/{path}"));
        assert!(request.url.query().is_none());
        if let Some(body) = body {
            assert_eq!(&request.body_json::<Value>().unwrap(), body);
        } else {
            assert!(request.body.is_empty());
        }
    }
}

#[tokio::test]
async fn github_file_requires_branch_and_both_multisegment_parameters_reject_traversal() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    let file = repo(json!({"path":"new.txt","message":"Create","content":"YWJj"}));
    for branch in [None, Some(json!(" ")), Some(Value::Null), Some(json!(42))] {
        let mut args = file.clone();
        if let Some(value) = branch {
            args["branch"] = value;
        }
        let error = error_text(call(&f, &auth, COMMIT, args).await).await;
        assert!(error.contains("branch"), "{error}");
    }
    for bad in [
        "src/../x",
        "src/%252e%252e/x",
        "src/%2fx",
        "src//x",
        "src\\x",
    ] {
        for (tool, args) in [
            (GET, repo(json!({"ref":bad}))),
            (
                COMMIT,
                repo(json!({"path":bad,"message":"Create","content":"YWJj","branch":"topic"})),
            ),
        ] {
            let error = error_text(call(&f, &auth, tool, args).await).await;
            assert!(error.contains("path"), "{error}");
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn github_chat_explains_possible_permission_errors_without_losing_provider_status() {
    for (slug, status, detail, hint) in [
        ("api-github", 404, "Not Found", "public_repo"),
        ("api-github-pat", 403, "Resource not accessible", "Contents"),
    ] {
        let (f, server, auth) = Box::pin(github(slug)).await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message":detail})))
            .mount(&server)
            .await;
        let text = error_text(
            call(
                &f,
                &auth,
                CREATE,
                repo(json!({"ref":"refs/heads/topic","sha":"base"})),
            )
            .await,
        )
        .await;
        assert!(
            text.contains(&status.to_string()) && text.contains(detail) && text.contains(hint),
            "{text}"
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn github_sync_adds_searchable_operations_without_expanding_a_saved_key_scope() {
    for slug in ["api-github", "api-github-pat"] {
        let f = Box::pin(orchestrator_fixture("github_saved_scope")).await;
        let db = &f.state.db;
        let server = MockServer::start().await;
        let (catalog, service) = connection(&f, slug, &server).await;
        let existing =
            test_utils::test_service_endpoint(&catalog, "get_authenticated_user", "GET", "/user");
        db.collection::<crate::models::service_endpoint::ServiceEndpoint>("service_endpoints")
            .insert_one(&existing)
            .await
            .unwrap();
        test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
        let key = crate::services::key_service::create_api_key(
            db,
            &f.owner,
            "restricted",
            "proxy",
            None,
            None,
            Some(std::slice::from_ref(&service)),
            None,
            Some(false),
            Some(false),
            Some(false),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let selection = crate::models::agent_operation_scope::OperationSelection {
            expected_revision: 0,
            all_operations: false,
            endpoint_ids: vec![existing.id.clone()],
            rules: vec![],
            contract_digest: None,
            inputs: Default::default(),
        };
        Box::pin(scopes::set_key(db, &f.owner, &key.id, &service, &selection))
            .await
            .unwrap();
        Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
            .await
            .unwrap();
        let auth = authenticate(&f).await;
        for (query, tool) in [
            ("create branch", CREATE),
            ("commit file", COMMIT),
            ("get ref", GET),
        ] {
            let found = result(
                direct_call(&f, &auth, "nyx__search_tools", json!({"query":query})).await,
                false,
            )
            .await;
            let entry = found["matches"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == tool)
                .expect(tool);
            assert_eq!(entry["service_id"], service);
            if tool == COMMIT {
                assert!(
                    entry["inputSchema"]["required"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|field| field == "branch")
                );
            }
        }
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key.full_key.parse().unwrap());
        let restricted = authenticate_mcp(&f.state, &headers, false).await.unwrap();
        let visible = load_all_services_for_meta_tools(&f.state, &restricted)
            .await
            .unwrap();
        let personal = visible.iter().find(|s| s.service_id == service).unwrap();
        assert_eq!(personal.endpoints.len(), 1);
        assert_eq!(personal.endpoints[0].endpoint_id, existing.id);
        for (name, args) in [
            (GET, json!({"ref":"heads/main"})),
            (CREATE, json!({"ref":"refs/heads/topic","sha":"base"})),
            (
                COMMIT,
                json!({"branch":"topic","path":"new.txt","message":"Create","content":"YWJj"}),
            ),
        ] {
            let denied = error_text(call(&f, &restricted, name, repo(args)).await).await;
            assert!(denied.contains("scope"), "{denied}");
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn github_startup_defers_only_the_file_write_until_old_readers_drain() {
    use crate::{models::security_replica, services::security_readiness_service as readiness};
    let f = Box::pin(orchestrator_fixture("github_mixed")).await;
    let db = &f.state.db;
    let (catalog, _) = connection(&f, "api-github", &MockServer::start().await).await;
    let old = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &old, catalog_spec_sync::GITHUB_FILE_WRITE).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    let rows = db.collection::<bson::Document>("service_endpoints");
    let write = doc! {"service_id":&catalog,"name":"create_or_update_file","is_active":true};
    assert_eq!(
        rows.count_documents(doc! {"service_id":&catalog,"is_active":true})
            .await
            .unwrap(),
        27
    );
    assert_eq!(rows.count_documents(write.clone()).await.unwrap(), 0);
    db.collection::<security_replica::SecurityReplica>(security_replica::COLLECTION_NAME)
        .delete_one(doc! {"_id":old.id})
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(25), async {
        while rows.count_documents(write.clone()).await.unwrap() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("startup completes publication without another restart");
}

#[tokio::test]
async fn github_synced_tools_gate_branch_and_file_writes_alongside_pull_requests() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    for (mode, ask_change, ask_file) in [
        (AccessMode::Autopilot, false, false),
        (AccessMode::Nyxmode, false, true),
        (AccessMode::AskEveryTime, true, true),
    ] {
        set_access_mode(&f, mode).await;
        for (tool, args, asks) in [
            (
                CREATE,
                json!({"ref":"refs/heads/topic","sha":"base"}),
                ask_change,
            ),
            (
                COMMIT,
                json!({"branch":"topic","path":"new.txt","message":"Create","content":"YWJj"}),
                ask_file,
            ),
            (
                PR,
                json!({"head":"topic","base":"main","title":"Change"}),
                ask_change,
            ),
        ] {
            let value = result(direct_call(&f, &auth, tool, repo(args)).await, asks).await;
            if asks {
                assert_eq!(
                    value["error"], "acknowledgement_required",
                    "{mode:?} {tool}"
                );
            } else {
                assert_eq!(value["ok"], true, "{mode:?} {tool}");
            }
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 5);
    let writes: Vec<_> = requests
        .iter()
        .filter(|req| req.method.as_str() == "PUT")
        .collect();
    assert_eq!(writes.len(), 1);
    assert!(writes[0].body_json::<Value>().unwrap().get("sha").is_none());
}

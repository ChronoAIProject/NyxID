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
const MERGE: &str = "personal__merge_pull_request";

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
async fn github_file_requires_branch_and_multisegment_parameters_reject_traversal() {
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
            ("personal__delete_ref", repo(json!({"ref":bad}))),
            ("personal__get_combined_status", repo(json!({"ref":bad}))),
            (
                "personal__list_check_runs_for_ref",
                repo(json!({"ref":bad})),
            ),
            ("personal__get_commit", repo(json!({"ref":bad}))),
            ("personal__compare_commits", repo(json!({"basehead":bad}))),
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
async fn github_issue_and_pr_writes_send_only_the_expected_method_path_and_body() {
    let (f, server, auth) = Box::pin(github("api-github")).await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    let issue = json!({"issue_number":12});
    let pr = json!({"pull_number":7});
    let cases = [
        (
            "update_issue",
            "PATCH",
            "issues/12",
            issue.clone(),
            json!({"assignees":["octo"],"milestone":2,"state":"closed","state_reason":"completed"}),
        ),
        (
            "add_labels",
            "POST",
            "issues/12/labels",
            issue.clone(),
            json!({"labels":["bug","triage"]}),
        ),
        (
            "add_assignees",
            "POST",
            "issues/12/assignees",
            issue,
            json!({"assignees":["octo"]}),
        ),
        (
            "update_pull_request",
            "PATCH",
            "pulls/7",
            pr.clone(),
            json!({"title":"Fix","body":"Details","base":"release/x","state":"open"}),
        ),
        (
            "create_pull_request_review",
            "POST",
            "pulls/7/reviews",
            pr.clone(),
            json!({"event":"REQUEST_CHANGES","commit_id":"checked","body":"See inline",
            "comments":[{"path":"src/lib.rs","body":"Adjust","line":4,"side":"RIGHT",
                         "start_line":2,"start_side":"RIGHT"}]}),
        ),
        (
            "reply_to_review_comment",
            "POST",
            "pulls/7/comments/19/replies",
            json!({"pull_number":7,"comment_id":19}),
            json!({"body":"Done"}),
        ),
        (
            "request_reviewers",
            "POST",
            "pulls/7/requested_reviewers",
            pr.clone(),
            json!({"reviewers":["octo"],"team_reviewers":["maintainers"]}),
        ),
        (
            "update_pull_request_branch",
            "PUT",
            "pulls/7/update-branch",
            pr.clone(),
            json!({"expected_head_sha":"checked"}),
        ),
        (
            "rerun_failed_jobs",
            "POST",
            "actions/runs/5/rerun-failed-jobs",
            json!({"run_id":5}),
            json!({"enable_debug_logging":true}),
        ),
        (
            "rerun_failed_jobs",
            "POST",
            "actions/runs/5/rerun-failed-jobs",
            json!({"run_id":5}),
            Value::Null,
        ),
        (
            "merge_pull_request",
            "PUT",
            "pulls/7/merge",
            pr,
            json!({"sha":"checked","merge_method":"squash","commit_title":"Fix","commit_message":"Details"}),
        ),
        (
            "delete_ref",
            "DELETE",
            "git/refs/heads/feature/x",
            json!({"ref":"heads/feature/x"}),
            Value::Null,
        ),
    ];
    for (name, _, _, params, body) in &cases {
        let mut args = repo(params.clone());
        if let Some(fields) = body.as_object() {
            // MCP wraps optional JSON bodies and flattens required objects.
            if *name == "rerun_failed_jobs" {
                args["body"] = body.clone();
            } else {
                args.as_object_mut().unwrap().extend(fields.clone());
            }
        }
        let reply = result(
            call(&f, &auth, &format!("personal__{name}"), args).await,
            false,
        )
        .await;
        assert_eq!(reply["ok"], true, "{name}");
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), cases.len());
    for (request, (name, method, path, _, body)) in requests.iter().zip(cases) {
        assert_eq!(request.method.as_str(), method, "{name}");
        assert_eq!(
            request.url.path(),
            format!("/repos/octo/example/{path}"),
            "{name}"
        );
        assert!(request.url.query().is_none(), "{name}");
        if body.is_null() {
            assert!(request.body.is_empty(), "{name}");
        } else {
            assert_eq!(request.body_json::<Value>().unwrap(), body, "{name}");
        }
    }
}

#[tokio::test]
async fn github_commit_reads_preserve_ref_segments_and_query_parameters() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    for (name, key, value, path) in [
        (
            "get_combined_status",
            "ref",
            "heads/feature/x",
            "commits/heads/feature/x/status",
        ),
        (
            "list_check_runs_for_ref",
            "ref",
            "heads/feature/x",
            "commits/heads/feature/x/check-runs",
        ),
        (
            "get_commit",
            "ref",
            "heads/feature/x",
            "commits/heads/feature/x",
        ),
        (
            "compare_commits",
            "basehead",
            "main...feature/x",
            "compare/main...feature/x",
        ),
    ] {
        let args = repo(json!({(key):value, "page":2}));
        let reply = result(
            call(&f, &auth, &format!("personal__{name}"), args).await,
            false,
        )
        .await;
        assert_eq!(reply["ok"], true, "{name}");
        let requests = server.received_requests().await.unwrap();
        let request = requests.last().unwrap();
        assert_eq!(request.method.as_str(), "GET");
        assert_eq!(request.url.path(), format!("/repos/octo/example/{path}"));
        assert_eq!(request.url.query(), Some("page=2"));
        assert!(request.body.is_empty());
    }
}

#[tokio::test]
async fn github_merge_refuses_unchecked_heads_and_missing_or_invalid_methods_before_dispatch() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    for (field, invalid) in [
        (
            "sha",
            vec![None, Some(json!(" \t")), Some(Value::Null), Some(json!(42))],
        ),
        (
            "merge_method",
            vec![None, Some(json!("fast-forward")), Some(json!(false))],
        ),
    ] {
        for value in invalid {
            let mut args = repo(json!({"pull_number":7,"sha":"checked","merge_method":"squash"}));
            if let Some(value) = value {
                args[field] = value;
            } else {
                args.as_object_mut().unwrap().remove(field);
            }
            let error = error_text(call(&f, &auth, MERGE, args).await).await;
            assert!(error.contains(field), "{error}");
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

async fn github_key(f: &Fixture, service: &str) -> crate::services::key_service::CreatedApiKey {
    test_utils::set_agent_operation_scopes_enabled(&f.state.db, &f.owner, true).await;
    crate::services::key_service::create_api_key(
        &f.state.db,
        &f.owner,
        "restricted",
        "proxy",
        None,
        None,
        Some(&[service.to_owned()]),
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
    .unwrap()
}

#[tokio::test]
async fn github_operation_scopes_pin_repositories_and_merge_inputs_on_mcp_and_proxy() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let f = Box::pin(orchestrator_fixture("github_key")).await;
    let server = MockServer::start().await;
    let db = &f.state.db;
    let (catalog, service) = connection(&f, "api-github-pat", &server).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    let key = github_key(&f, &service).await;
    let options = Box::pin(scopes::key_options(db, &f.owner, &key.id))
        .await
        .unwrap();
    let options = options.iter().find(|s| s.service_id == service).unwrap();
    let id = |method: &str, path: &str| {
        options
            .operations
            .iter()
            .find(|op| op.method == method && op.path == path)
            .unwrap()
            .endpoint_id
            .clone()
    };
    let pr = id("GET", "/repos/{owner}/{repo}/pulls/{pull_number}");
    let checks = id("GET", "/repos/{owner}/{repo}/commits/{ref}/check-runs");
    let merge = id("PUT", "/repos/{owner}/{repo}/pulls/{pull_number}/merge");
    let limit = json!({"path":{
        "owner":{"type":"exact","value":"octo"},
        "repo":{"type":"one_of","values":["example","site"]}
    }});
    let mut selection: crate::models::agent_operation_scope::OperationSelection =
        serde_json::from_value(json!({
            "expected_revision":options.revision, "endpoint_ids":[pr,checks],
            "inputs":{(pr):limit,(checks):limit}
        }))
        .unwrap();
    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let router = router.with_state(f.state.clone());
    let mut expected = 0;
    for with_merge in [false, true] {
        if with_merge {
            selection.endpoint_ids.push(merge.clone());
            let merge_limits = json!({
                "path": {
                    "owner": {"type":"exact","value":"octo"},
                    "repo": {"type":"exact","value":"example"},
                    "pull_number": {"type":"exact","value":"7"}
                },
                "body": {
                    "type":"object", "required":["sha","merge_method"],
                    "properties":{
                        "sha":{"type":"exact","value":"checked"},
                        "merge_method":{"type":"exact","value":"squash"}
                    }
                }
            });
            selection
                .inputs
                .insert(merge.clone(), serde_json::from_value(merge_limits).unwrap());
        }
        let (_, revision) = Box::pin(scopes::set_key(db, &f.owner, &key.id, &service, &selection))
            .await
            .unwrap();
        selection.expected_revision = revision;
        let checked = json!({"sha":"checked","merge_method":"squash"});
        for (tool, owner, repo, body, allowed) in [
            ("list_check_runs_for_ref", "octo", "site", Value::Null, true),
            (
                "list_check_runs_for_ref",
                "other",
                "site",
                Value::Null,
                false,
            ),
            (
                "list_check_runs_for_ref",
                "octo",
                "elsewhere",
                Value::Null,
                false,
            ),
            (
                "merge_pull_request",
                "octo",
                "example",
                checked.clone(),
                with_merge,
            ),
            (
                "merge_pull_request",
                "other",
                "example",
                checked.clone(),
                false,
            ),
            ("merge_pull_request", "octo", "site", checked.clone(), false),
            (
                "merge_pull_request",
                "octo",
                "example",
                json!({"sha":"other","merge_method":"squash"}),
                false,
            ),
            (
                "merge_pull_request",
                "octo",
                "example",
                json!({"merge_method":"squash"}),
                false,
            ),
        ] {
            let mut args = json!({"owner":owner,"repo":repo});
            let (method, suffix) = if let Some(fields) = body.as_object() {
                args["pull_number"] = json!(7);
                args.as_object_mut().unwrap().extend(fields.clone());
                ("PUT", "pulls/7/merge")
            } else {
                args["ref"] = json!("heads/feature/x");
                ("GET", "commits/heads/feature/x/check-runs")
            };
            let mcp = Request::post("/mcp")
                .body(Body::from(
                    json!({
                        "jsonrpc":"2.0","id":1,"method":"tools/call",
                        "params":{"name":format!("personal__{tool}"),"arguments":args}
                    })
                    .to_string(),
                ))
                .unwrap();
            let rest = |uri: String| {
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(if body.is_null() {
                        Body::empty()
                    } else {
                        Body::from(body.to_string())
                    })
                    .unwrap()
            };
            let route = format!("repos/{owner}/{repo}/{suffix}");
            let slug = rest(format!("/api/v1/proxy/s/personal/{route}"));
            let via = rest(format!(
                "/api/v1/proxy/{catalog}/{route}?_nyxid_via={service}"
            ));
            for (typed, mut req) in [(true, mcp), (false, slug), (false, via)] {
                req.headers_mut()
                    .insert("x-api-key", key.full_key.parse().unwrap());
                req.headers_mut()
                    .insert("content-type", "application/json".parse().unwrap());
                let response = Box::pin(router.clone().oneshot(req)).await.unwrap();
                if typed {
                    if allowed {
                        assert_eq!(result(response, false).await["ok"], true);
                    } else {
                        let message = error_text(response).await;
                        assert!(
                            message.contains("scope") || message.contains("sha"),
                            "{message}"
                        );
                    }
                } else {
                    assert_eq!(
                        response.status(),
                        if allowed { 200 } else { 403 },
                        "{owner}/{repo}/{suffix}"
                    );
                }
                expected += usize::from(allowed);
                let calls = server.received_requests().await.unwrap();
                assert_eq!(calls.len(), expected);
                if allowed {
                    let last = calls.last().unwrap();
                    assert_eq!(last.url.path(), format!("/{route}"));
                    assert_eq!(last.method.as_str(), method);
                }
            }
        }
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
        let key = github_key(&f, &service).await;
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
            ("merge_pull_request", MERGE),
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
            if tool == MERGE {
                let required = entry["inputSchema"]["required"].as_array().unwrap();
                for field in ["sha", "merge_method"] {
                    assert!(required.iter().any(|value| value == field));
                }
                assert_eq!(
                    entry["inputSchema"]["properties"]["merge_method"]["enum"],
                    json!(["merge", "squash", "rebase"])
                );
            }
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
            (
                MERGE,
                json!({"pull_number":7,"sha":"checked","merge_method":"merge"}),
            ),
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
        51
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
async fn github_startup_defers_merge_and_post_edits_until_old_readers_drain() {
    use crate::{models::security_replica, services::security_readiness_service as readiness};
    let f = Box::pin(orchestrator_fixture("github_pr_mixed")).await;
    let db = &f.state.db;
    let (catalog, _) = connection(&f, "api-github-pat", &MockServer::start().await).await;
    let old = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &old, catalog_spec_sync::GITHUB_PR_WRITE).await;
    let rows = db.collection::<bson::Document>("service_endpoints");
    let gated = [
        "merge_pull_request",
        "create_pull_request_review",
        "request_reviewers",
        "add_labels",
        "add_assignees",
        "rerun_failed_jobs",
    ];
    let filter = doc! {"service_id":&catalog, "name":{"$in":gated.to_vec()}};
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    assert_eq!(rows.count_documents(filter.clone()).await.unwrap(), 0);
    assert_eq!(
        rows.count_documents(doc! {"service_id":&catalog,"is_active":true})
            .await
            .unwrap(),
        46
    );
    db.collection::<security_replica::SecurityReplica>(security_replica::COLLECTION_NAME)
        .delete_one(doc! {"_id":old.id})
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(25), async {
        while rows.count_documents(filter.clone()).await.unwrap() != gated.len() as u64 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("all deferred operations publish without another restart");

    let merge = rows
        .find_one(doc! {"service_id":&catalog,"name":"merge_pull_request","is_active":true})
        .await
        .unwrap()
        .unwrap();
    let id = merge.get_str("_id").unwrap();
    rows.update_one(doc! {"_id":id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    assert_eq!(
        rows.count_documents(doc! {"service_id":&catalog})
            .await
            .unwrap(),
        52
    );
    assert_eq!(
        rows.count_documents(doc! {"_id":id,"is_active":false})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn github_synced_tools_gate_branch_and_file_writes_alongside_pull_requests() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    for (mode, ask_change, ask_destructive) in [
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
                ask_destructive,
            ),
            (
                MERGE,
                json!({"pull_number":7,"sha":"checked","merge_method":"merge"}),
                ask_destructive,
            ),
            (
                "personal__delete_ref",
                json!({"ref":"heads/feature/x"}),
                ask_destructive,
            ),
            (
                "personal__add_labels",
                json!({"issue_number":7,"labels":["bug"]}),
                ask_change,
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
    assert_eq!(requests.len(), 9);
    let writes: Vec<_> = requests
        .iter()
        .filter(|req| req.url.path().contains("/contents/"))
        .collect();
    assert_eq!(writes.len(), 1);
    assert!(writes[0].body_json::<Value>().unwrap().get("sha").is_none());
}

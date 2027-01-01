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

pub(super) async fn connection(f: &Fixture, slug: &str, server: &MockServer) -> (String, String) {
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

async fn enable_workspace_search(f: &Fixture) {
    use crate::services::feature_flag_service as flags;

    let db = &f.state.db;
    for key in [
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
        flags::WORKSPACES_FLAG_KEY,
        flags::WORKSPACE_SETUP_FLAG_KEY,
    ] {
        flags::set_platform_override(
            db,
            key,
            &flags::FlagTarget::User(f.owner.clone()),
            true,
            &f.owner,
        )
        .await
        .unwrap();
    }
    let now = bson::DateTime::now();
    db.collection::<bson::Document>(crate::models::guild_share::COLLECTION_NAME)
        .insert_one(doc! {
            "_id":"share", "user_id":&f.owner, "agent_id":&f.chat.agent_id,
            "runtime_id":"runtime", "workspace_id":"workspace", "member_id":"member", "remote_id":"agent",
            "desired":true, "status":"active", "tools":"read_and_create", "may_be_live":true,
            "generation":1_i64, "observed_generation":1_i64, "created_at":now, "updated_at":now
        })
        .await.unwrap();
}

#[tokio::test]
async fn workspace_agent_limit_is_visible_in_both_search_details() {
    let f = Box::pin(orchestrator_fixture("workspace_search_limit")).await;
    enable_workspace_search(&f).await;
    let name = "nyxid__guild_list_agents";
    let compact = signature_row(&f, name).await;
    let hint = compact["hint"].as_str().unwrap();
    assert!(hint.contains("directly") && hint.contains("limit: at most 25"));
    let auth = authenticate(&f).await;
    let full = result(
        direct_call(
            &f,
            &auth,
            "nyx__search_tools",
            json!({"query":name,"detail":"full"}),
        )
        .await,
        false,
    )
    .await;
    assert_eq!(full["matches"][0]["name"], name);
    assert_eq!(
        full["matches"][0]["inputSchema"]["properties"]["limit"]["maximum"],
        25
    );
}

#[tokio::test]
async fn private_workspace_search_keeps_related_tools_with_and_without_github() {
    let f = Box::pin(orchestrator_fixture("workspace_search")).await;
    enable_workspace_search(&f).await;
    set_access_mode(&f, AccessMode::Autopilot).await;
    let server = MockServer::start().await;
    let mut misses = Vec::new();
    for connected in [false, true] {
        if connected {
            connection(&f, "api-github", &server).await;
            Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(
                &f.state.db,
            ))
            .await
            .unwrap();
        }
        let auth = authenticate(&f).await;
        for (query, required) in [
            ("add a schedule", "nyxid__create_schedule"),
            ("add a reminder", "nyxid__reminder"),
            ("change an agent", "nyxid__update_subagent"),
            ("change the agent name", "nyxid__update_subagent"),
            ("department", "nyxid__guild_list_agents"),
            ("my department", "nyxid__guild_list_agents"),
            ("who leads the department", "nyxid__guild_list_agents"),
            ("schedule a task", "nyxid__create_schedule"),
            ("schedule a task", "nyxid__workspace_recurring"),
            ("cancel a task", "nyxid__workspace_answer"),
            ("cancel a task", "nyxid__delete_schedule"),
        ] {
            let response =
                direct_call(&f, &auth, "nyx__search_tools", json!({"query":query})).await;
            let found = result(response, false).await;
            let rows = found["matches"].as_array().unwrap();
            let names: Vec<_> = rows
                .iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect();
            if !names.contains(&required) {
                misses.push(format!(
                    "{query:?} (GitHub {connected}) missing {required} in {names:?}"
                ));
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[tokio::test]
async fn private_workspace_search_with_github_fits_the_chat_budget() {
    let (f, _server, auth) = Box::pin(github("api-github")).await;
    enable_workspace_search(&f).await;
    let create = "nyxid__guild_create_work";
    let draft = "nyxid__draft_workspace";
    let answer = "nyxid__workspace_answer";
    let list = "nyxid__guild_list_workspaces";
    let workspace = &[answer, list, "nyxid__workspace_recurring"];
    let schedules = &[
        "nyxid__create_schedule",
        "nyxid__list_schedules",
        "nyxid__update_schedule",
        "nyxid__delete_schedule",
    ];
    let cases: &[(&str, &[&str])] = &[
        ("workspace", workspace),
        ("my workspace", workspace),
        ("schedule", schedules),
        ("my schedule", schedules),
        ("create a new workspace", &[draft]),
        ("create an agent", &["nyxid__spawn_subagent"]),
        ("create a new agent", &["nyxid__spawn_subagent"]),
        ("create_issue", &["personal__create_issue"]),
        ("list workspaces", &[list]),
        (
            "list agents",
            &["nyxid__list_subagents", "nyxid__guild_list_agents"],
        ),
        ("start a goal", &["nyxid__remember", list, create]),
        ("start a new goal", &[create]),
        ("start workspace work", &[list, create]),
        ("hand work to", &[create]),
        ("give work to", &[answer, create]),
        ("assign", &["personal__add_assignees", create]),
        ("delegate", &[create]),
        ("ask an agent to do", &[create]),
        ("new task", &[create]),
        ("new goal", &[create]),
        ("new work", &[create]),
        (
            "issue",
            &[
                "personal__list_repo_issues",
                "personal__create_issue",
                "personal__create_issue_comment",
                "personal__list_issue_comments",
                "personal__get_issue",
                "personal__update_issue",
                "personal__search_issues",
                create,
            ],
        ),
        ("ticket", &[create]),
        ("who is working on what", &["nyxid__guild_list_open_work"]),
        ("what is waiting for me", &[answer]),
        ("what needs me", &[answer]),
        ("what do you need from me", &[answer]),
        (
            "add an agent",
            &["nyxid__set_agent_sharing", "nyxid__set_agent_skills", draft],
        ),
        ("add a department", &[draft]),
        ("change the coordinator", &[draft]),
        ("make a schedule", &["nyxid__workspace_recurring"]),
        (
            "Which tools can you use to hand work to an agent in a workspace?",
            &[create],
        ),
    ];
    let mut misses = Vec::new();
    for &(query, required) in cases {
        let response = direct_call(&f, &auth, "nyx__search_tools", json!({"query":query})).await;
        let found = result(response, false).await;
        if query == "create a new workspace" {
            let rows = found["matches"].as_array().unwrap();
            assert!(rows[0]["inputSchema"].is_object());
            let short = rows
                .iter()
                .find(|row| row.get("inputSchema").is_none())
                .unwrap();
            let name = &short["name"];
            let lookup = direct_call(&f, &auth, "nyx__search_tools", json!({"query":name})).await;
            let full = result(lookup, false).await;
            assert_eq!(full["count"], 1);
            assert_eq!(full["omitted"], 0);
            assert_eq!(full["matches"][0]["name"], *name);
            assert!(full["matches"][0]["inputSchema"].is_object());
        }
        let names: Vec<_> = found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        let top = &names[..names.len().min(3.max(required.len()))];
        if top.first() != required.first() || !required.iter().all(|name| top.contains(name)) {
            misses.push(format!("{query:?} expected {required:?}, got {names:?}"));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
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

pub(super) async fn github_key(
    f: &Fixture,
    service: &str,
) -> crate::services::key_service::CreatedApiKey {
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
            ("update_ref", UPDATE_REF),
            ("dispatch_workflow", DISPATCH),
            ("review_pending_deployments", REVIEW),
            ("get_workflow_job_log", LOG),
        ] {
            let found = crate::services::mcp_service::github::job_log::MOCK_ORIGINS
                .scope((server.uri(), server.uri()), async {
                    result(
                        direct_call(&f, &auth, "nyx__search_tools", json!({"query":query})).await,
                        false,
                    )
                    .await
                })
                .await;
            let entry = found["matches"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == tool)
                .expect(tool);
            assert_eq!(entry["service_id"], service);
            if tool == LOG {
                let properties = &entry["inputSchema"]["properties"];
                assert_eq!(properties["tail_lines"]["type"], "integer");
                assert_eq!(properties["contains"]["type"], "string");
            }
            if tool == UPDATE_REF {
                assert!(entry["inputSchema"]["properties"].get("force").is_none());
            }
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
            (REVIEW, deployment("rejected")),
            (DISPATCH, json!({"workflow_id":"ci.yml","ref":"dev"})),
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
        79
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
        74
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
        80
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
                "personal__create_blob",
                json!({"content":"text"}),
                ask_change,
            ),
            (
                "personal__create_tree",
                json!({"base_tree":"base","tree":[{"path":"a","mode":"100644","type":"blob","content":"text"}]}),
                ask_change,
            ),
            (
                "personal__create_commit",
                json!({"message":"test","tree":"tree","parents":["parent"]}),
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
    assert_eq!(requests.len(), 15);
    let writes: Vec<_> = requests
        .iter()
        .filter(|req| req.url.path().contains("/contents/"))
        .collect();
    assert_eq!(writes.len(), 1);
    assert!(writes[0].body_json::<Value>().unwrap().get("sha").is_none());
}

const DISPATCH: &str = "personal__dispatch_workflow";
const REVIEW: &str = "personal__review_pending_deployments";
const LOG: &str = "personal__get_workflow_job_log";

fn deployment(state: &str) -> Value {
    json!({"run_id":51,"environment_ids":[31,33],"state":state,"comment":"Review complete"})
}

#[tokio::test]
async fn github_actions_writes_send_expected_requests() {
    let (f, server, auth) = Box::pin(github("api-github")).await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"workflow_run_id":51})))
        .mount(&server)
        .await;
    let workflow = json!({"workflow_id":"ci.yml"});
    let run = json!({"run_id":51});
    let variable = json!({"name":"MODE","value":"test"});
    let debug = json!({"enable_debug_logging":true});
    let inputs = json!({"clean":true,"count":2,"target":"linux"});
    let cases = [
        (
            "dispatch_workflow",
            "POST",
            "workflows/ci.yml/dispatches",
            json!({"workflow_id":"ci.yml","ref":"dev","inputs":inputs}),
            json!({"ref":"dev","inputs":inputs,"return_run_details":true}),
        ),
        (
            "dispatch_workflow",
            "POST",
            "workflows/7/dispatches",
            json!({"workflow_id":7,"ref":"dev","return_run_details":false}),
            json!({"ref":"dev","return_run_details":false}),
        ),
        (
            "rerun_workflow",
            "POST",
            "runs/51/rerun",
            json!({"run_id":51,"body":debug}),
            debug,
        ),
        (
            "rerun_workflow_job",
            "POST",
            "jobs/9/rerun",
            json!({"job_id":9,"body":{"enable_debugger":true}}),
            json!({"enable_debugger":true}),
        ),
        (
            "cancel_workflow_run",
            "POST",
            "runs/51/cancel",
            run.clone(),
            Value::Null,
        ),
        (
            "enable_workflow",
            "PUT",
            "workflows/ci.yml/enable",
            workflow.clone(),
            Value::Null,
        ),
        (
            "create_repo_variable",
            "POST",
            "variables",
            variable.clone(),
            variable.clone(),
        ),
        (
            "update_repo_variable",
            "PATCH",
            "variables/OLD",
            json!({"name":"OLD","body":variable}),
            variable,
        ),
        (
            "review_pending_deployments",
            "POST",
            "runs/51/pending_deployments",
            deployment("approved"),
            json!({"environment_ids":[31,33],"state":"approved","comment":"Review complete"}),
        ),
        (
            "review_pending_deployments",
            "POST",
            "runs/51/pending_deployments",
            deployment("rejected"),
            json!({"environment_ids":[31,33],"state":"rejected","comment":"Review complete"}),
        ),
        (
            "approve_workflow_run",
            "POST",
            "runs/51/approve",
            run.clone(),
            Value::Null,
        ),
        (
            "disable_workflow",
            "PUT",
            "workflows/ci.yml/disable",
            workflow,
            Value::Null,
        ),
        (
            "force_cancel_workflow_run",
            "POST",
            "runs/51/force-cancel",
            run.clone(),
            Value::Null,
        ),
        ("delete_workflow_run", "DELETE", "runs/51", run, Value::Null),
        (
            "delete_repo_variable",
            "DELETE",
            "variables/MODE",
            json!({"name":"MODE"}),
            Value::Null,
        ),
    ];
    for (name, method, path, args, body) in cases {
        let value = result(
            call(&f, &auth, &format!("personal__{name}"), repo(args)).await,
            false,
        )
        .await;
        assert_eq!(value["workflow_run_id"], 51);
        let requests = server.received_requests().await.unwrap();
        let req = requests.last().unwrap();
        assert_eq!(req.method.as_str(), method, "{name}");
        assert_eq!(
            req.url.path(),
            format!("/repos/octo/example/actions/{path}")
        );
        assert!(req.url.query().is_none());
        if body.is_null() {
            assert!(req.body.is_empty(), "{name}");
        } else {
            assert_eq!(req.body_json::<Value>().unwrap(), body, "{name}");
        }
    }
}

#[tokio::test]
async fn github_actions_validate_dispatch_and_review_before_dispatch() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    let many: serde_json::Map<_, _> = (1..=26).map(|i| (format!("arg{i}"), json!(i))).collect();
    for args in [
        json!({}),
        json!({"ref":" "}),
        json!({"ref":42}),
        json!({"ref":"dev","return_run_details":"false"}),
        json!({"ref":"dev","inputs":many}),
        json!({"ref":"dev","inputs":{"data":"x".repeat(65_536)}}),
        json!({"ref":"dev","inputs":[]}),
        json!({"ref":"dev","inputs":{"v":[]}}),
        json!({"ref":"dev","inputs":{"v":null}}),
    ] {
        let mut args = repo(args);
        args["workflow_id"] = json!("ci.yml");
        let error = error_text(call(&f, &auth, DISPATCH, args).await).await;
        assert!(
            error.contains("ref")
                || error.contains("inputs")
                || error.contains("return_run_details")
                || error.contains("body"),
            "{error}"
        );
    }
    for (field, value) in [
        ("state", json!("approve")),
        ("comment", Value::Null),
        ("environment_ids", json!([])),
        ("environment_ids", json!(["31"])),
    ] {
        let mut args = repo(deployment("approved"));
        args[field] = value;
        assert!(
            error_text(call(&f, &auth, REVIEW, args).await)
                .await
                .contains(field)
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn github_actions_keys_enforce_workflow_branch_and_rejection_only_environment_ids() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let f = Box::pin(orchestrator_fixture("github_actions_key")).await;
    let db = &f.state.db;
    let server = MockServer::start().await;
    let (_, service) = connection(&f, "api-github-pat", &server).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let router = router.with_state(f.state.clone());
    for (tool, template, path, body, cases) in [
        (
            DISPATCH,
            "workflows/{workflow_id}/dispatches",
            json!({"workflow_id":{"type":"exact","value":"ci.yml"}}),
            json!({"type":"object","required":["ref"],"properties":{"ref":{"type":"exact","value":"dev"},"return_run_details":{"type":"boolean"}}}),
            vec![
                ("example", "ci.yml", json!({"ref":"dev"}), true),
                ("example", "other.yml", json!({"ref":"dev"}), false),
                ("site", "ci.yml", json!({"ref":"dev"}), false),
                ("example", "ci.yml", json!({"ref":"main"}), false),
                (
                    "example",
                    "ci.yml",
                    json!({"ref":"dev","inputs":{"extra":true}}),
                    false,
                ),
            ],
        ),
        (
            REVIEW,
            "runs/{run_id}/pending_deployments",
            json!({}),
            json!({"type":"object","required":["state","environment_ids","comment"],"properties":{
                "state":{"type":"exact","value":"rejected"},
                "environment_ids":{"type":"array","max_items":2,"items":{"type":"one_of","values":[31,33]}},
                "comment":{"type":"string","max_length":200}
            }}),
            vec![
                (
                    "example",
                    "51",
                    json!({"state":"rejected","environment_ids":[31,33],"comment":"Hold"}),
                    true,
                ),
                (
                    "example",
                    "51",
                    json!({"state":"approved","environment_ids":[31],"comment":"OK"}),
                    false,
                ),
                (
                    "site",
                    "51",
                    json!({"state":"rejected","environment_ids":[31],"comment":"Hold"}),
                    false,
                ),
                (
                    "example",
                    "51",
                    json!({"state":"rejected","environment_ids":[31,99],"comment":"Hold"}),
                    false,
                ),
            ],
        ),
    ] {
        let key = github_key(&f, &service).await;
        let options = Box::pin(scopes::key_options(db, &f.owner, &key.id))
            .await
            .unwrap();
        let options = options.iter().find(|s| s.service_id == service).unwrap();
        let route = format!("/repos/{{owner}}/{{repo}}/actions/{template}");
        let id = &options
            .operations
            .iter()
            .find(|op| op.method == "POST" && op.path == route)
            .unwrap()
            .endpoint_id;
        let mut limits = path;
        limits["owner"] = json!({"type":"exact","value":"octo"});
        limits["repo"] = json!({"type":"exact","value":"example"});
        let selection = serde_json::from_value(
            json!({"expected_revision":options.revision,"endpoint_ids":[id],
            "inputs":{(id):{"path":limits,"query":{},"body":body}}}),
        )
        .unwrap();
        Box::pin(scopes::set_key(db, &f.owner, &key.id, &service, &selection))
            .await
            .unwrap();
        for (repository, resource, body, allowed) in cases {
            let mut args = body.clone();
            args["owner"] = json!("octo");
            args["repo"] = json!(repository);
            let path = if tool == DISPATCH {
                args["workflow_id"] = json!(resource);
                format!("workflows/{resource}/dispatches")
            } else {
                args["run_id"] = json!(51);
                format!("runs/{resource}/pending_deployments")
            };
            for typed in [true, false] {
                let before = server.received_requests().await.unwrap().len();
                let (uri, payload) = if typed {
                    (
                        "/mcp".to_string(),
                        json!({"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":tool,"arguments":args}}),
                    )
                } else {
                    (
                        format!("/api/v1/proxy/s/personal/repos/octo/{repository}/actions/{path}"),
                        body.clone(),
                    )
                };
                let request = Request::post(uri)
                    .header("x-api-key", &key.full_key)
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap();
                let response = Box::pin(router.clone().oneshot(request)).await.unwrap();
                if !typed {
                    assert_eq!(response.status(), if allowed { 200 } else { 403 });
                } else if allowed {
                    assert_eq!(result(response, false).await["ok"], true);
                } else {
                    assert!(error_text(response).await.contains("scope"));
                }
                assert_eq!(
                    server.received_requests().await.unwrap().len(),
                    before + usize::from(allowed)
                );
            }
        }
    }
}

#[tokio::test]
async fn github_actions_deployment_read_card_and_provider_refusals() {
    let (f, server, auth) = Box::pin(github("api-github")).await;
    let waiting = json!([{"environment":{"id":31,"name":"production"},"wait_timer":10,"wait_timer_started_at":null,
        "reviewers":[{"type":"User","reviewer":{"login":"release"}}],"current_user_can_approve":false},
        {"environment":{"id":33,"name":"staging"}}, {"environment":{"id":44,"name":"unselected"}}]);
    Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(
            "/repos/octo/example/actions/runs/51/pending_deployments",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(&waiting))
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(|req: &wiremock::Request| {
            let (status, message) = if req.body_json::<Value>().unwrap()["state"] == "approved" {
                (422, "Self-reviews are not allowed")
            } else {
                (403, "You are not a required reviewer")
            };
            ResponseTemplate::new(status).set_body_json(json!({"message":message}))
        })
        .mount(&server)
        .await;
    assert_eq!(
        result(
            call(
                &f,
                &auth,
                "personal__list_pending_deployments",
                repo(json!({"run_id":51}))
            )
            .await,
            false
        )
        .await,
        waiting
    );
    let mut reads = 1;
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        set_access_mode(&f, mode).await;
        for state in ["approved", "rejected"] {
            let response = direct_call(&f, &auth, REVIEW, repo(deployment(state))).await;
            reads += 1;
            let requests = server.received_requests().await.unwrap();
            assert_eq!(
                requests
                    .iter()
                    .filter(|req| req.method.as_str() == "GET")
                    .count(),
                reads
            );
            if matches!(mode, AccessMode::Autopilot) {
                let message = error_text(response).await;
                assert!(
                    message.contains("required reviewer")
                        && message.contains("own run")
                        && message.contains("current_user_can_approve"),
                    "{message}"
                );
            } else {
                let card = result(response, true).await;
                assert_eq!(card["error"], "acknowledgement_required");
                let summary = card["summary"].as_str().unwrap();
                for detail in [
                    "octo/example",
                    "run 51",
                    state,
                    "production (id 31), staging (id 33)",
                ] {
                    assert!(summary.contains(detail), "{summary}");
                }
                assert!(!summary.contains("Review complete") && !summary.contains("unselected"));
                assert_eq!(requests.len(), reads);
            }
        }
    }
    assert_eq!(server.received_requests().await.unwrap().len(), reads + 2);
}

#[tokio::test]
async fn github_actions_startup_only_defers_underclassified_operations_and_log_reader() {
    use crate::{models::security_replica, services::security_readiness_service as readiness};
    let f = Box::pin(orchestrator_fixture("github_actions_mixed")).await;
    let db = &f.state.db;
    let server = MockServer::start().await;
    let (catalog, _) = connection(&f, "api-github", &server).await;
    let old = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &old, catalog_spec_sync::GITHUB_ACTIONS_WRITE)
        .await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    let rows = db.collection::<bson::Document>("service_endpoints");
    let gated = [
        "get_workflow_job_log",
        "dispatch_workflow",
        "rerun_workflow",
        "rerun_workflow_job",
        "cancel_workflow_run",
        "approve_workflow_run",
        "review_pending_deployments",
        "force_cancel_workflow_run",
        "disable_workflow",
    ];
    let filter = doc! {"service_id":&catalog,"name":{"$in":gated.to_vec()}};
    assert_eq!(rows.count_documents(filter.clone()).await.unwrap(), 0);
    assert_eq!(
        rows.count_documents(doc! {"service_id":&catalog,"is_active":true})
            .await
            .unwrap(),
        80 - gated.len() as u64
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
    .expect("deferred operations publish after drain");
}

#[tokio::test]
async fn github_actions_workflow_scope_errors_cover_files_merges_and_branch_updates() {
    for (slug, permission) in [
        ("api-github", "workflow scope"),
        ("api-github-pat", "Workflows write"),
    ] {
        let (f, server, auth) = Box::pin(github(slug)).await;
        Mock::given(any()).respond_with(ResponseTemplate::new(403).set_body_json(json!({"message":"refusing to allow an OAuth App to create or update workflow without workflow scope"}))).mount(&server).await;
        for (tool, args) in [
            (
                COMMIT,
                json!({"path":".github/workflows/ci.yml","message":"Edit","content":"YQ==","branch":"dev"}),
            ),
            (
                MERGE,
                json!({"pull_number":7,"sha":"checked","merge_method":"merge"}),
            ),
            (
                "personal__update_pull_request_branch",
                json!({"pull_number":7,"expected_head_sha":"checked"}),
            ),
        ] {
            let message = error_text(call(&f, &auth, tool, repo(args)).await).await;
            assert!(
                message.contains("403")
                    && message.contains("reconnect")
                    && message.contains(permission),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn github_actions_log_reader_is_private_on_chat_scoped_mcp_and_unchanged_on_proxy() {
    use crate::services::mcp_service::github::job_log::MOCK_ORIGINS;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let f = Box::pin(orchestrator_fixture("github_log")).await;
    let db = &f.state.db;
    let server = MockServer::start().await;
    let storage = MockServer::start().await;
    let (_, service) = connection(&f, "api-github-pat", &server).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    let auth = authenticate(&f).await;
    let key = github_key(&f, &service).await;
    let options = Box::pin(scopes::key_options(db, &f.owner, &key.id))
        .await
        .unwrap();
    let options = options.iter().find(|s| s.service_id == service).unwrap();
    let id = &options
        .operations
        .iter()
        .find(|op| op.path.ends_with("/jobs/{job_id}/logs"))
        .unwrap()
        .endpoint_id;
    let selection = serde_json::from_value(
        json!({"expected_revision":options.revision,"endpoint_ids":[id],
        "inputs":{(id):{"path":{"job_id":{"type":"exact","value":"9"}},"query":{}}}}),
    )
    .unwrap();
    Box::pin(scopes::set_key(db, &f.owner, &key.id, &service, &selection))
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", key.full_key.parse().unwrap());
    let scoped = authenticate_mcp(&f.state, &headers, false).await.unwrap();
    const LOCATION: &str =
        "https://productionresultssa32.blob.core.windows.net/log?sig=private-marker";
    const JOB: &str = "/repos/octo/example/actions/jobs/9";
    let polls = AtomicUsize::new(0);
    Mock::given(wiremock::matchers::path(JOB))
        .respond_with(move |_: &wiremock::Request| {
            let status = if polls.fetch_add(1, Ordering::SeqCst) == 0 {
                "in_progress"
            } else {
                "completed"
            };
            ResponseTemplate::new(200).set_body_json(json!({"id":9,"status":status}))
        })
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::path(format!("{JOB}/logs")))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", LOCATION)
                .set_body_string(LOCATION),
        )
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                "initial\n2026-01-02T15:41:20.1234567Z \x1b[31merror\x1b[0m\nlast\n",
            ),
        )
        .mount(&storage)
        .await;
    let captured = crate::slow_log::capture_warnings(MOCK_ORIGINS.scope(
        (server.uri(), storage.uri()),
        async {
            for (who, via_meta, label) in [
                (
                    &auth,
                    true,
                    "This job is still running. Its log is incomplete.",
                ),
                (&auth, false, "Job log ("),
                (&scoped, false, "Job log snapshot."),
            ] {
                let args = repo(json!({"job_id":9,"tail_lines":2}));
                let response = if via_meta {
                    call(&f, who, LOG, args).await
                } else {
                    direct_call(&f, who, LOG, args).await
                };
                let bytes = axum::body::to_bytes(response.into_body(), 100_000)
                    .await
                    .unwrap();
                assert!(!String::from_utf8_lossy(&bytes).contains("private-marker"));
                let reply: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(reply["result"]["isError"], false, "{reply}");
                let text = reply["result"]["content"][0]["text"].as_str().unwrap();
                assert!(
                    text.contains(label)
                        && text.ends_with("error\nlast")
                        && text.contains("omitted")
                        && !text.contains("initial"),
                    "{text}"
                );
            }
            let denied =
                error_text(direct_call(&f, &scoped, LOG, repo(json!({"job_id":10}))).await).await;
            assert!(denied.contains("scope"));
        },
    ))
    .await;
    assert!(!captured.contains("private-marker"));
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 5);
    for (index, req) in calls.into_iter().enumerate() {
        assert_eq!(
            req.url.path(),
            if index % 2 == 0 {
                "/repos/octo/example/actions/jobs/9/logs"
            } else {
                JOB
            }
        );
        assert!(req.url.query().is_none() && req.body.is_empty());
    }
    let requests = storage.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    for req in requests {
        assert_eq!(req.method.as_str(), "GET");
        assert!(req.url.query() == Some("sig=private-marker"));
        for name in ["authorization", "cookie", "referer", "x-api-key"] {
            assert!(req.headers.get(name).is_none());
        }
    }
    let turn = crate::services::assistant_nyxagent::get(db, &f.owner, &f.row.id)
        .await
        .unwrap()
        .active_turn
        .unwrap();
    assert!(!turn.activities.is_empty());
    assert!(
        !serde_json::to_string(&turn.activities)
            .unwrap()
            .contains("private-marker")
    );
    let audit: Vec<_> = db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(
        audit
            .iter()
            .any(|r| r.get_str("event_type").ok() == Some("assistant_mcp_tool_call"))
    );
    assert!(
        audit
            .iter()
            .all(|r| !r.to_string().contains("private-marker"))
    );
    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let router = router.with_state(f.state.clone());
    let config = Request::get("/api/v1/mcp/config")
        .header("x-api-key", &key.full_key)
        .body(Body::empty())
        .unwrap();
    let response = Box::pin(router.clone().oneshot(config)).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), 100_000)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("get_workflow_job_log"));
    let req = Request::get("/api/v1/proxy/s/personal/repos/octo/example/actions/jobs/9/logs")
        .header("x-api-key", key.full_key)
        .body(Body::empty())
        .unwrap();
    let response = Box::pin(router.oneshot(req)).await.unwrap();
    assert_eq!(response.status(), 302);
    assert!(response.headers().get("location").is_some());
    assert_eq!(storage.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn github_sync_refreshes_stock_merge_guidance_and_preserves_admin_edits() {
    use crate::models::service_endpoint::{COLLECTION_NAME, ServiceEndpoint};
    const OLD_MERGE: &str = "Merge a pull request at the checked head SHA\n\nMerge only after verifying reviews and checks for head.sha. GitHub refuses a changed head. A draft must be marked ready on GitHub first.";
    for slug in ["api-github", "api-github-pat"] {
        let (f, server, auth) = Box::pin(github(slug)).await;
        let db = &f.state.db;
        let rows = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
        let filter = doc! {"name":"merge_pull_request"};
        let original = rows.find_one(filter.clone()).await.unwrap().unwrap();
        let expected = original.description.as_deref().unwrap();
        assert!(expected.contains("or asks you to go ahead"));
        rows.update_one(filter.clone(),doc! {"$set":{"description":OLD_MERGE,
            "request_body_schema.properties.sha.description":"Exact head.sha whose reviews and checks were verified."}})
            .await.unwrap();
        rows.update_one(
            doc! {"name":"rerun_failed_jobs"},
            doc! {"$set":{"description":null,"is_active":false}},
        )
        .await
        .unwrap();
        Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
            .await
            .unwrap();
        let updated = rows.find_one(filter.clone()).await.unwrap().unwrap();
        assert_eq!(updated.id, original.id);
        assert_eq!(updated.description, original.description);
        assert_eq!(updated.request_body_schema, original.request_body_schema);
        assert_eq!(
            updated.operation_generation,
            original.operation_generation + 1
        );
        let found = result(
            direct_call(
                &f,
                &auth,
                "nyx__search_tools",
                json!({"query":"merge_pull_request"}),
            )
            .await,
            false,
        )
        .await;
        let entry = found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == MERGE)
            .unwrap();
        assert!(
            entry["description"]
                .as_str()
                .unwrap()
                .contains("or asks you to go ahead"),
            "{entry}"
        );
        assert!(
            entry["inputSchema"]["properties"]["sha"]["description"]
                .as_str()
                .unwrap()
                .contains("person can supply")
        );
        assert!(server.received_requests().await.unwrap().is_empty());

        // A nearly identical human edit is not a stock description.
        let custom = format!("{OLD_MERGE} Team guidance.");
        rows.update_one(filter.clone(), doc! {"$set":{"description":&custom}})
            .await
            .unwrap();
        for _ in 0..2 {
            Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
                .await
                .unwrap();
            let edited = rows.find_one(filter.clone()).await.unwrap().unwrap();
            assert_eq!(edited.description.as_deref(), Some(custom.as_str()));
            assert_eq!(edited.operation_generation, updated.operation_generation);
            let paused = rows
                .find_one(doc! {"name":"rerun_failed_jobs"})
                .await
                .unwrap()
                .unwrap();
            assert!(paused.description.is_none() && !paused.is_active);
        }
    }
}

#[tokio::test]
async fn github_actions_review_stale_ids_stop_before_card_or_write_and_names_are_escaped() {
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    let hostile = format!("prod\n<@all>\u{202e}**(id 42){}", "x".repeat(500));
    Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(
            "/repos/octo/example/actions/runs/51/pending_deployments",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"environment":{"id":33,"name":hostile}},
            {"environment":{"id":31,"name":"production"}}
        ])))
        .mount(&server)
        .await;
    for mode in [AccessMode::Autopilot, AccessMode::Nyxmode] {
        set_access_mode(&f, mode).await;
        let mut args = repo(deployment("approved"));
        args["environment_ids"] = json!([31, 32]);
        let refusal = error_text(call(&f, &auth, REVIEW, args).await).await;
        assert!(
            refusal.contains("id 32 is not waiting on this run"),
            "{refusal}"
        );
    }
    assert!(
        acks::history(&f.state.db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .is_empty()
    );
    let mut args = repo(deployment("approved"));
    let card = result(call(&f, &auth, REVIEW, args.clone()).await, true).await;
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.contains("production (id 31), prod") && summary.contains("… (id 33)"),
        "{summary}"
    );
    assert!(summary.len() < 300 && !summary.contains(['\n', '<', '@', '>', '\u{202e}', '*']));
    assert!(!summary.contains("(id 42)"));
    let id = card["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
        .await
        .unwrap();
    args["acknowledgement_id"] = json!(id);
    args["environment_ids"] = json!([31]);
    let refusal = error_text(direct_call(&f, &auth, REVIEW, args).await).await;
    assert!(refusal.contains("acknowledgement"), "{refusal}");
    let requests = server.received_requests().await.unwrap();
    assert!(requests.iter().all(|req| req.method.as_str() == "GET"
        && req.body.is_empty()
        && req.url.query().is_none()));
}

fn review_policy(
    f: &Fixture,
    catalog: &str,
) -> crate::models::service_approval_config::ServiceApprovalConfig {
    use crate::models::service_approval_config::ServiceApprovalConfig;
    let now = chrono::Utc::now();
    ServiceApprovalConfig {
        disabled: false,
        grant_expiry_days: None,
        approvers: Default::default(),
        id: uuid::Uuid::new_v4().to_string(),
        user_id: f.owner.clone(),
        service_id: catalog.to_owned(),
        service_name: "GitHub".into(),
        approval_required: true,
        approval_mode: Default::default(),
        rules: vec![
            serde_json::from_value(json!({"methods":["GET"],"effect":"auto_allow"})).unwrap(),
        ],
        default_effect: Some(
            crate::models::service_approval_config::ApprovalEffect::RequireApproval,
        ),
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn github_actions_review_receipts_and_unavailable_names() {
    use crate::models::service_approval_config::{COLLECTION_NAME, ServiceApprovalConfig};
    let (f, server, auth) = Box::pin(github("api-github")).await;
    let db = &f.state.db;
    let gets = AtomicUsize::new(0);
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(move |_: &wiremock::Request| {
            if gets.fetch_add(1, Ordering::SeqCst) == 0 {
                return ResponseTemplate::new(403).set_body_json(json!({"message":"denied"}));
            }
            ResponseTemplate::new(200).set_body_json(json!([
                {"environment":{"id":33,"name":"staging"}},
                {"environment":{"id":31,"name":"production"}}
            ]))
        })
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    set_access_mode(&f, AccessMode::AskEveryTime).await;
    let card = result(
        call(&f, &auth, REVIEW, repo(deployment("approved"))).await,
        true,
    )
    .await;
    let fallback = "IDs [31, 33]. Environment names could not be checked.";
    assert!(
        card["summary"].as_str().unwrap().contains(fallback),
        "{card}"
    );
    set_access_mode(&f, AccessMode::Autopilot).await;
    let named = "production (id 31), staging (id 33)";
    let catalog = db
        .collection::<bson::Document>("downstream_services")
        .find_one(doc! {"slug":"api-github"})
        .await
        .unwrap()
        .unwrap();
    let config = review_policy(&f, catalog.get_str("_id").unwrap());
    for (index, (state, reason, label)) in [
        ("rejected", "access_mode", named),
        ("approved", "approval", named),
        ("rejected", "approval", fallback),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 1 {
            db.collection::<ServiceApprovalConfig>(COLLECTION_NAME)
                .insert_one(&config)
                .await
                .unwrap();
        } else if index == 2 {
            // GET would require separate service approval. It must be skipped.
            db.collection::<bson::Document>(COLLECTION_NAME)
                .update_one(doc! {"_id":&config.id}, doc! {"$set":{"rules":[]}})
                .await
                .unwrap();
        }
        let reply = result(
            call(&f, &auth, REVIEW, repo(deployment(state))).await,
            false,
        )
        .await;
        assert_eq!(reply["ok"], true);
        let rows = acks::history(db, &f.owner, &f.row.id).await.unwrap();
        let receipts: Vec<_> = rows
            .iter()
            .filter(|row| row.decided_by.as_deref() == Some("access_mode"))
            .collect();
        assert_eq!(receipts.len(), index + 1);
        assert!(
            receipts.iter().any(|row| {
                row.confirmation.as_ref().unwrap().reason == reason
                    && row.summary.contains("octo/example, run 51")
                    && row.summary.contains(state)
                    && row.summary.contains(label)
                    && !row.summary.contains("Review complete")
            }),
            "{:?}",
            receipts
                .iter()
                .map(|row| (&row.summary, &row.confirmation.as_ref().unwrap().reason))
                .collect::<Vec<_>>()
        );
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["GET", "GET", "POST", "GET", "POST", "POST"]
    );
}

#[tokio::test]
async fn github_actions_platform_review_uses_ids_even_with_service_approval() {
    let f = Box::pin(orchestrator_fixture("github_review_platform")).await;
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    let mut catalog = test_utils::test_auto_connected_catalog_service();
    catalog.slug = "api-github".into();
    catalog.base_url = server.uri();
    catalog.service_category = "internal".into();
    let db = &f.state.db;
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    let auth = authenticate(&f).await;
    let tool = "api-github__review_pending_deployments";
    set_access_mode(&f, AccessMode::Nyxmode).await;
    let card = result(
        direct_call(&f, &auth, tool, repo(deployment("approved"))).await,
        true,
    )
    .await;
    let fallback = "IDs [31, 33]. Environment names could not be checked.";
    assert!(
        card["summary"].as_str().unwrap().contains(fallback),
        "{card}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    db.collection::<crate::models::service_approval_config::ServiceApprovalConfig>(
        crate::models::service_approval_config::COLLECTION_NAME,
    )
    .insert_one(review_policy(&f, &catalog.id))
    .await
    .unwrap();
    set_access_mode(&f, AccessMode::Autopilot).await;
    let reply = result(
        call(&f, &auth, tool, repo(deployment("rejected"))).await,
        false,
    )
    .await;
    assert_eq!(reply["ok"], true);
    let rows = acks::history(db, &f.owner, &f.row.id).await.unwrap();
    let receipt = rows.iter().find(|row| row.status == "allowed").unwrap();
    assert_eq!(receipt.confirmation.as_ref().unwrap().reason, "approval");
    assert!(
        receipt.summary.contains("rejected") && receipt.summary.contains(fallback),
        "{}",
        receipt.summary
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "POST");
}

#[tokio::test]
async fn github_actions_http_approval_receipt_includes_ids_without_a_lookup() {
    use crate::models::service_approval_config::{COLLECTION_NAME, ServiceApprovalConfig};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let (f, server, _) = Box::pin(github("api-github")).await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    let db = &f.state.db;
    let catalog = db
        .collection::<bson::Document>("downstream_services")
        .find_one(doc! {"slug":"api-github"})
        .await
        .unwrap()
        .unwrap();
    db.collection::<ServiceApprovalConfig>(COLLECTION_NAME)
        .insert_one(review_policy(&f, catalog.get_str("_id").unwrap()))
        .await
        .unwrap();
    let key = credentials::load_for_conversation(db, &f.state.encryption_keys, &f.owner, &f.row.id)
        .await
        .unwrap()
        .unwrap();
    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let router = router.with_state(f.state.clone());
    let mut body = deployment("rejected");
    body.as_object_mut().unwrap().remove("run_id");
    let request = Request::post(
        "/api/v1/proxy/s/personal/repos/octo/example/actions/runs/51/pending_deployments",
    )
    .header("x-api-key", key.raw_key.as_str())
    .header("content-type", "application/json")
    .body(Body::from(body.to_string()))
    .unwrap();
    let response = Box::pin(router.oneshot(request)).await.unwrap();
    assert_eq!(response.status(), 200);
    let _ = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let rows = acks::history(db, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(rows.len(), 1);
    let receipt = &rows[0];
    assert_eq!(receipt.confirmation.as_ref().unwrap().reason, "approval");
    assert!(
        receipt
            .summary
            .contains("octo/example, run 51, state rejected")
            && receipt
                .summary
                .contains("IDs [31, 33]. Environment names could not be checked.")
            && !receipt.summary.contains("Review complete"),
        "{}",
        receipt.summary
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_json::<Value>().unwrap(), body);
}

const UPDATE_REF: &str = "personal__update_ref";

#[tokio::test]
async fn github_git_data_publishes_twelve_files_in_one_commit() {
    for slug in ["api-github", "api-github-pat"] {
        let (f, server, auth) = Box::pin(github(slug)).await;
        Mock::given(any())
            .respond_with(|req: &wiremock::Request| {
                let (status, body) = match req.url.path() {
                    "/repos/octo/example/git/commits/base" => {
                        (200, json!({"tree":{"sha":"parent-tree"}}))
                    }
                    "/repos/octo/example/git/blobs" => (201, json!({"sha":"blob"})),
                    "/repos/octo/example/git/trees" => (201, json!({"sha":"tree"})),
                    "/repos/octo/example/git/commits" => (201, json!({"sha":"commit"})),
                    "/repos/octo/example/git/refs/heads/feature/x" => {
                        (200, json!({"object":{"sha":"commit"}}))
                    }
                    _ => (404, json!({})),
                };
                ResponseTemplate::new(status).set_body_json(body)
            })
            .mount(&server)
            .await;

        let base = result(
            call(
                &f,
                &auth,
                "personal__get_git_commit",
                repo(json!({"commit_sha":"base"})),
            )
            .await,
            false,
        )
        .await;
        let blob_body = json!({"content":"YWJj","encoding":"base64"});
        let blob = result(
            direct_call(&f, &auth, "personal__create_blob", repo(blob_body.clone())).await,
            false,
        )
        .await;
        let mut entries =
            vec![json!({"path":"images/a.bin","mode":"100644","type":"blob","sha":blob["sha"]})];
        entries.push(json!({"path":"obsolete.txt","mode":"100644","type":"blob","sha":null}));
        for i in 1..11 {
            entries.push(json!({"path":format!("src/{i}.txt"),"mode":"100644","type":"blob","content":format!("text {i}")}));
        }
        let tree_body = json!({"base_tree":base["tree"]["sha"],"tree":entries});
        let tree = result(
            call(&f, &auth, "personal__create_tree", repo(tree_body.clone())).await,
            false,
        )
        .await;
        let commit_body = json!({"message":"One commit","parents":["base"],"tree":tree["sha"]});
        let commit = result(
            direct_call(
                &f,
                &auth,
                "personal__create_commit",
                repo(commit_body.clone()),
            )
            .await,
            false,
        )
        .await;
        let update = repo(json!({"ref":"heads/feature/x","sha":commit["sha"]}));
        let published = result(call(&f, &auth, UPDATE_REF, update).await, false).await;
        assert_eq!(published["object"]["sha"], "commit");
        let requests = server.received_requests().await.unwrap();
        let git: Vec<_> = requests
            .iter()
            .filter(|req| req.url.path().contains("/git/"))
            .collect();
        assert_eq!(git.len(), 5);
        for (req, (method, path, body)) in git.iter().zip([
            ("GET", "commits/base", None),
            ("POST", "blobs", Some(blob_body)),
            ("POST", "trees", Some(tree_body)),
            ("POST", "commits", Some(commit_body)),
            (
                "PATCH",
                "refs/heads/feature/x",
                Some(json!({"sha":"commit"})),
            ),
        ]) {
            assert_eq!(req.method.as_str(), method);
            assert_eq!(req.url.path(), format!("/repos/octo/example/git/{path}"));
            assert!(req.url.query().is_none());
            if let Some(body) = body {
                assert_eq!(req.body_json::<Value>().unwrap(), body);
            } else {
                assert!(req.body.is_empty());
            }
        }
    }
}

#[tokio::test]
async fn github_git_data_invalid_or_forced_writes_never_reach_github() {
    let (f, server, auth) = Box::pin(github("api-github")).await;
    for (name, args) in [
        (
            UPDATE_REF,
            json!({"ref":"heads/main","sha":"new","force":true}),
        ),
        (
            UPDATE_REF,
            json!({"ref":"heads/main","sha":"new","force":"true"}),
        ),
        (
            UPDATE_REF,
            json!({"ref":"heads/main","sha":"new","body":{"force":true}}),
        ),
        (UPDATE_REF, json!({"ref":"heads/main","sha":" "})),
        (UPDATE_REF, json!({"ref":"heads/../other","sha":"new"})),
        (UPDATE_REF, json!({"ref":"refs/heads/main","sha":"new"})),
        (
            "personal__create_blob",
            json!({"content":"data","encoding":"unsupported"}),
        ),
        (
            "personal__create_tree",
            json!({"tree":[{"path":"a","mode":"100644","type":"blob","content":"text"}]}),
        ),
        (
            "personal__create_tree",
            json!({"base_tree":"base","tree":[{"path":"a","mode":"100644","type":"blob","content":"text","sha":"old"}]}),
        ),
        (
            "personal__create_tree",
            json!({"base_tree":"base","tree":[{"path":"a","mode":"100644","type":"blob"}]}),
        ),
        (
            "personal__create_tree",
            json!({"base_tree":"base","tree":[{"path":"a","mode":"100644","type":"blob","sha":null,"content":"text"}]}),
        ),
        (
            "personal__create_commit",
            json!({"message":"test","tree":"tree","parents":[]}),
        ),
    ] {
        let text = error_text(call(&f, &auth, name, repo(args)).await).await;
        assert!(!text.is_empty());
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn github_update_ref_checks_default_and_protection_on_the_same_connection() {
    use crate::services::mcp_service::github::job_log::MOCK_ORIGINS;
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    Mock::given(any())
        .respond_with(|r: &wiremock::Request| {
            let data = match r.url.path() {
                "/repos/octo/example" => json!({"default_branch":"trunk"}),
                "/repos/octo/example/branches"
                    if r.url.query_pairs().any(|(k, v)| k == "page" && v == "2") =>
                {
                    json!([{"name":"topic/x","protected":false}])
                }
                "/repos/octo/example/branches" => {
                    let mut page = vec![
                        json!({"name":"trunk","protected":false}),
                        json!({"name":"release/x","protected":true}),
                        json!({"name":"unknown","protected":"false"}),
                    ];
                    page.extend(
                        (3..100).map(|i| json!({"name":format!("other/{i}"),"protected":false})),
                    );
                    json!(page)
                }
                _ => json!({"ok":true}),
            };
            ResponseTemplate::new(200).set_body_json(data)
        })
        .mount(&server)
        .await;

    MOCK_ORIGINS
        .scope((server.uri(), server.uri()), async {
            for (mode, name, reason) in [
                (AccessMode::Nyxmode, "topic/x", None),
                (AccessMode::Nyxmode, "trunk", Some("default branch")),
                (AccessMode::Nyxmode, "release/x", Some("protected branch")),
                (AccessMode::Nyxmode, "absent", Some("unverified")),
                (AccessMode::Nyxmode, "unknown", Some("unverified")),
                (
                    AccessMode::AskEveryTime,
                    "topic/x",
                    Some("unprotected branch"),
                ),
                (AccessMode::Autopilot, "trunk", None),
                (AccessMode::Autopilot, "release/x", None),
            ] {
                set_access_mode(&f, mode).await;
                let reference = format!("heads/{name}");
                let mut args = repo(json!({"ref":reference,"sha":"new"}));
                let response = if name == "topic/x" {
                    direct_call(&f, &auth, UPDATE_REF, args.clone()).await
                } else {
                    call(&f, &auth, UPDATE_REF, args.clone()).await
                };
                let value = result(response, reason.is_some()).await;
                if let Some(reason) = reason {
                    assert_eq!(value["error"], "acknowledgement_required");
                    let summary = value["summary"].as_str().unwrap();
                    for part in ["octo/example", &reference, reason, "new"] {
                        assert!(summary.contains(part), "{summary}");
                    }
                    if name == "trunk" {
                        let id = value["acknowledgement_id"].as_str().unwrap();
                        acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
                            .await
                            .unwrap();
                        args["acknowledgement_id"] = json!(id);
                        args["sha"] = json!("different");
                        let refusal =
                            error_text(direct_call(&f, &auth, UPDATE_REF, args).await).await;
                        assert!(refusal.contains("acknowledgement"), "{refusal}");
                    }
                } else {
                    assert_eq!(value["ok"], true);
                }
            }
        })
        .await;
    let requests = server.received_requests().await.unwrap();
    let writes: Vec<_> = requests
        .iter()
        .filter(|r| r.method.as_str() == "PATCH")
        .collect();
    assert_eq!(writes.len(), 3);
    let history = acks::history(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap();
    for (name, reason) in [
        ("heads/trunk", "default branch"),
        ("heads/release/x", "protected branch"),
    ] {
        assert!(history.iter().any(|row| {
            row.decided_by.as_deref() == Some("access_mode")
                && row.summary.contains("octo/example")
                && row.summary.contains(name)
                && row.summary.contains(reason)
                && row.summary.contains("new")
        }));
    }
    for r in requests.iter().filter(|r| r.method.as_str() == "GET") {
        assert!(r.body.is_empty());
        match r.url.path() {
            "/repos/octo/example" => assert!(r.url.query().is_none()),
            "/repos/octo/example/branches" => assert!(
                r.url
                    .query_pairs()
                    .any(|(k, v)| k == "per_page" && v == "100")
            ),
            _ => panic!("unexpected read"),
        }
    }
}

#[tokio::test]
async fn github_git_data_startup_defers_writes_also_on_hosted_mounts() {
    use crate::{models::security_replica, services::security_readiness_service as readiness};
    let f = Box::pin(orchestrator_fixture("github_git_mixed")).await;
    let db = &f.state.db;
    let (catalog, service) = connection(&f, "api-github", &MockServer::start().await).await;
    let row = db
        .collection::<bson::Document>("user_services")
        .find_one(doc! {"_id":&service})
        .await
        .unwrap()
        .unwrap();
    db.collection::<bson::Document>("user_endpoints").update_one(
        doc!{"_id":row.get_str("endpoint_id").unwrap()},
        doc!{"$set":{"openapi_spec_url":"https://nyx.example/api/v1/catalog-specs/github/openapi.json"}}
    ).await.unwrap();
    let old = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &old, catalog_spec_sync::GITHUB_GIT_WRITE).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(db))
        .await
        .unwrap();
    let writes = ["create_blob", "create_tree", "create_commit", "update_ref"];
    let rows = db.collection::<bson::Document>("service_endpoints");
    let filter = doc! {"service_id":&catalog,"name":{"$in":writes.to_vec()},"is_active":true};
    assert_eq!(rows.count_documents(filter.clone()).await.unwrap(), 0);
    assert_eq!(
        rows.count_documents(doc! {"service_id":&catalog,"is_active":true})
            .await
            .unwrap(),
        76
    );
    for ready in [false, true] {
        if ready {
            db.collection::<security_replica::SecurityReplica>(security_replica::COLLECTION_NAME)
                .delete_one(doc! {"_id":&old.id})
                .await
                .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(25), async {
                while rows.count_documents(filter.clone()).await.unwrap() != 4 {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            })
            .await
            .expect("deferred writes publish without another restart");
        }
        let all = Box::pin(mcp_service::load_operation_catalog(
            db,
            &f.state.node_ws_manager,
            &f.owner,
            mcp_service::NodeScope::Unrestricted,
            mcp_service::ServiceScope::Unrestricted,
        ))
        .await
        .unwrap();
        let mounted = all
            .services
            .iter()
            .find(|s| s.service_id == service)
            .unwrap();
        assert!(
            mounted
                .endpoints
                .iter()
                .any(|e| e.name == "get_git_commit" && e.endpoint_id.starts_with("op_"))
        );
        for name in writes {
            assert_eq!(
                mounted.endpoints.iter().any(|e| e.name == name),
                ready,
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn github_update_ref_scoped_key_cannot_force_on_proxy_or_borrow_reads() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let (f, server, mut auth) = Box::pin(github("api-github")).await;
    let db = &f.state.db;
    let service = db
        .collection::<bson::Document>("user_services")
        .find_one(doc! {"slug":"personal","user_id":&f.owner})
        .await
        .unwrap()
        .unwrap();
    let id = service.get_str("_id").unwrap();
    let key = github_key(&f, id).await;
    let options = Box::pin(scopes::key_options(db, &f.owner, &key.id))
        .await
        .unwrap();
    let option = options.iter().find(|o| o.service_id == id).unwrap();
    let patch = option
        .operations
        .iter()
        .find(|op| {
            op.method == "PATCH" && op.path == crate::services::catalog_spec_registry::GITHUB_REFS
        })
        .unwrap();
    let selection = serde_json::from_value(
        json!({"expected_revision":option.revision,"endpoint_ids":[patch.endpoint_id]}),
    )
    .unwrap();
    Box::pin(scopes::set_key(db, &f.owner, &key.id, id, &selection))
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", key.full_key.parse().unwrap());
    auth.assistant_operation_scopes = authenticate_mcp(&f.state, &headers, false)
        .await
        .unwrap()
        .assistant_operation_scopes;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    let args = repo(json!({"sha":"new","ref":"heads/topic"}));
    let card = crate::services::mcp_service::github::job_log::MOCK_ORIGINS
        .scope((server.uri(), server.uri()), async {
            result(call(&f, &auth, UPDATE_REF, args).await, true).await
        })
        .await;
    assert!(card["summary"].as_str().unwrap().contains("unverified"));
    assert!(server.received_requests().await.unwrap().is_empty());

    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let router = router.with_state(f.state.clone());
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .mount(&server)
        .await;
    let path = "/api/v1/proxy/s/personal/repos/octo/example/git/refs/heads/topic";
    for (query, body, expected) in [
        ("", r#"{"sha":"new","force":true}"#, 400),
        ("", r#"{"sha":"new","sha":"other"}"#, 400),
        ("?force=true", r#"{"sha":"new"}"#, 400),
        ("", r#"{"sha":"new"}"#, 200),
    ] {
        let request = Request::builder()
            .method("PATCH")
            .uri(format!("{path}{query}"))
            .header("content-type", "application/json")
            .header("x-api-key", &key.full_key)
            .body(Body::from(body))
            .unwrap();
        let response = Box::pin(router.clone().oneshot(request)).await.unwrap();
        assert_eq!(response.status(), expected);
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "PATCH");
}

#[tokio::test]
async fn github_update_ref_unavailable_metadata_and_moved_branch_keep_the_checked_target() {
    use crate::services::mcp_service::github::job_log::MOCK_ORIGINS;
    let (f, server, auth) = Box::pin(github("api-github")).await;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message":"denied"})))
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::method("PATCH"))
        .respond_with(
            ResponseTemplate::new(422)
                .set_body_json(json!({"message":"Update is not a fast forward"})),
        )
        .mount(&server)
        .await;
    MOCK_ORIGINS
        .scope((server.uri(), server.uri()), async {
            let mut args = repo(json!({"ref":"heads/topic","sha":"checked"}));
            let card = result(call(&f, &auth, UPDATE_REF, args.clone()).await, true).await;
            let summary = card["summary"].as_str().unwrap();
            assert!(summary.contains("unverified") && summary.contains("heads/topic"));
            let id = card["acknowledgement_id"].as_str().unwrap();
            acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
                .await
                .unwrap();
            args["acknowledgement_id"] = json!(id);
            let refusal = error_text(call(&f, &auth, UPDATE_REF, args).await).await;
            assert!(
                refusal.contains("422") && refusal.contains("get_ref"),
                "{refusal}"
            );
        })
        .await;

    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["GET", "GET", "PATCH"]
    );
    let sent = requests.last().unwrap();
    assert_eq!(sent.url.path(), "/repos/octo/example/git/refs/heads/topic");
    assert!(sent.url.query().is_none());
    assert_eq!(sent.body_json::<Value>().unwrap(), json!({"sha":"checked"}));
}

#[tokio::test]
async fn program_github_metadata_does_not_dispatch_the_write() {
    use crate::handlers::mcp_transport::program::{self, Disposition};
    use crate::services::mcp_service::github::job_log::MOCK_ORIGINS;
    let (f, server, auth) = Box::pin(github("api-github-pat")).await;
    let polls = AtomicUsize::new(0);
    Mock::given(any()).respond_with(move |request: &wiremock::Request| {
        let value = match request.url.path() {
            "/repos/octo/example" => json!({"default_branch":"main"}),
            "/repos/octo/example/branches" => json!([{"name":"release","protected":true}]),
            _ if polls.fetch_add(1, Ordering::SeqCst) == 0 => json!([{"environment":{"id":31,"name":"prod"}}]),
            _ => json!([{"environment":{"id":31,"name":"prod"}},{"environment":{"id":33,"name":"test"}}]),
        };
        ResponseTemplate::new(200).set_body_json(value)
    }).mount(&server).await;
    let call = |name, args: Value| {
        let (f, auth) = (&f, &auth);
        async move {
            program::call(
                &f.state,
                auth,
                None,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                name,
                &args.to_string(),
            )
            .await
        }
    };
    set_access_mode(&f, AccessMode::Nyxmode).await;
    MOCK_ORIGINS
        .scope((server.uri(), server.uri()), async {
            let args = repo(deployment("approved"));
            let refused = call(REVIEW, args.clone()).await;
            assert!(
                matches!(refused.disposition, Disposition::NotSent),
                "{refused:?}"
            );
            let waiting = call(REVIEW, args).await;
            assert!(
                matches!(waiting.disposition, Disposition::Waiting(_)),
                "{waiting:?}"
            );
            let catalog = f
                .state
                .db
                .collection::<bson::Document>("downstream_services")
                .find_one(doc! {"slug":"api-github-pat"})
                .await
                .unwrap()
                .unwrap();
            let mut policy = review_policy(&f, catalog.get_str("_id").unwrap());
            policy.default_effect =
                Some(crate::models::service_approval_config::ApprovalEffect::Deny);
            f.state
                .db
                .collection("service_approval_configs")
                .insert_one(policy)
                .await
                .unwrap();
            let protected =
                call(UPDATE_REF, repo(json!({"ref":"heads/release","sha":"new"}))).await;
            assert!(
                matches!(protected.disposition, Disposition::NotSent),
                "{protected:?}"
            );
        })
        .await;
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 4);
    assert!(sent.iter().all(|r| r.method.as_str() == "GET"));
}

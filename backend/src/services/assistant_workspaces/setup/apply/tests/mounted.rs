use super::*;
use crate::{
    handlers::{assistant_team, assistant_workspaces},
    models::{
        assistant_conversation, downstream_service, service_endpoint, user_endpoint, user_service,
    },
    services::{
        agent_operation_scope_service as scopes, api_docs_service,
        proxy_authorization::CanonicalPath,
    },
    test_utils::{
        set_agent_operation_scopes_enabled, test_auth_user, test_auto_connected_catalog_service,
        test_service_endpoint,
    },
};
use axum::{
    Json,
    body::to_bytes,
    extract::{Path, State},
};

const SPEC: &str = "https://reports.example.com/openapi.json";

pub(super) fn publish(f: &fixtures::Fixture, paths: Value) {
    api_docs_service::cache_test_spec(
        SPEC,
        Some(&f.owner),
        json!({"openapi":"3.1.0","info":{"title":"Reports","version":"1"},"paths":paths}),
    );
}

async fn mount(f: &fixtures::Fixture, slug: &str, catalog: Option<&str>, url: &str) -> String {
    let db = &f.state.db;
    set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let service = fixtures::connected(db, &f.owner, slug, "https://example.com").await;
    let connection = db
        .collection::<Document>(user_service::COLLECTION_NAME)
        .find_one_and_update(
            doc! {"_id":&service},
            doc! {"$set":{"catalog_service_id":catalog}},
        )
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>(user_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":connection.get_str("endpoint_id").unwrap()},
            doc! {"$set":{"openapi_spec_url":url}},
        )
        .await
        .unwrap();
    service
}

pub(super) async fn catalog(f: &fixtures::Fixture) -> (String, String) {
    let db = &f.state.db;
    let catalog = test_auto_connected_catalog_service();
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let read = test_service_endpoint(&catalog.id, "catalog_name", "GET", "/reports/{id}");
    let write = test_service_endpoint(&catalog.id, "edit", "POST", "/reports/{id}");
    db.collection::<service_endpoint::ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .insert_many([&write, &read])
        .await
        .unwrap();
    (mount(f, "catalog", Some(&catalog.id), SPEC).await, read.id)
}

fn get(view: &Value, service: &str, path: &str) -> Value {
    let row = view["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == service)
        .unwrap();
    let id = &row["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == path && e["method"] == "GET")
        .unwrap()["id"];
    assert!(id.as_str().unwrap().starts_with("op_"));
    id.clone()
}

// Run through the specialist write and then check its receipt as the next
// worker would, without needing publication to another runtime.
async fn install(
    f: &fixtures::Fixture,
    person: Person,
    card: &Value,
) -> assistant_agent::AssistantAgent {
    let db = &f.state.db;
    let id = proposal_id(card);
    prepared(f, person, card, false).await;
    let head = claim(db, Some(id)).await.unwrap().unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let mut run = head.creation.clone().unwrap();
    for slot in 0..run.steps.len() {
        if result(&run, "agent", Some(1)).is_some() {
            break;
        }
        let work = Work {
            state: &f.state,
            person,
            head: &head,
            payload: &payload,
            plan: &plan,
            run: &run,
        };
        Box::pin(execute(&work, slot)).await.unwrap();
        run = store::current(db, &f.owner, id)
            .await
            .unwrap()
            .creation
            .unwrap();
        let step = &run.steps[slot];
        assert!(
            step.result.is_some(),
            "{} failed {:?}",
            step.kind,
            step.reason
        );
    }
    Box::pin(inventory::check_step(
        &f.state,
        person,
        &plan,
        &payload["resolved"],
        &run,
        &[1],
    ))
    .await
    .unwrap();
    db.collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":result(&run, "agent", Some(1)).unwrap()})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn mounted_ids_mean_the_reviewed_routes_on_the_specialist_and_first_key() {
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let (stored, stable_id) = catalog(&f).await;
    let custom = mount(&f, "custom", None, SPEC).await;
    publish(
        &f,
        json!({"/reports/{id}":{"get":{"operationId":"read_report"},"post":{}}, "/private":{"get":{}}}),
    );
    let chat = propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"service_id":stored}),
    )
    .await
    .unwrap();
    let page = human(&f.state, person, "", Request::Inventory)
        .await
        .unwrap();
    let id = get(&chat, &stored, "/reports/{id}");
    assert_eq!(id, get(&page, &custom, "/reports/{id}"));
    assert_ne!(id, stable_id);
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":stored,"endpoint_ids":[stable_id]}, {"id":custom,"endpoint_ids":["read_report"]}]);
    let card = Box::pin(reviewed(&f, person, &p)).await;
    for grant in card["plan"]["agents"][1]["services"].as_array().unwrap() {
        assert_eq!(grant["endpoint_ids"], json!([id]));
    }
    for grant in card["agents"][1]["added"]["services"].as_array().unwrap() {
        assert_eq!(grant["all_operations"], false);
        assert_eq!(grant["operations"].as_array().unwrap().len(), 1);
        assert_eq!(grant["operations"][0]["id"], id);
        assert_eq!(grant["operations"][0]["path"], "/reports/{id}");
    }
    let writer = Box::pin(install(&f, person, &card)).await;
    let db = &f.state.db;
    let home = db
        .collection::<assistant_conversation::AssistantConversation>(
            assistant_conversation::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":writer.home_conversation_id.as_ref().unwrap()})
        .await
        .unwrap()
        .unwrap();
    let key = db
        .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":home.credential_api_key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(writer.operation_scopes, key.assistant_operation_scopes);
    assert_eq!(
        writer.operation_scopes[&stored].operations[0]
            .endpoint_id
            .as_ref(),
        Some(&stable_id)
    );
    assert_eq!(
        writer.operation_scopes[&custom].operations[0].endpoint_id,
        None
    );
    publish(
        &f,
        json!({"/private":{"get":{"operationId":"read_report"}}}),
    );
    for service in [&stored, &custom] {
        assert_eq!(writer.operation_scopes[service].operations.len(), 1);
        for (method, path, allowed) in [
            ("GET", "/reports/42", true),
            ("POST", "/reports/42", false),
            ("GET", "/private", false),
        ] {
            assert_eq!(
                scopes::authorize(
                    &key.assistant_operation_scopes,
                    service,
                    None,
                    None,
                    method,
                    &CanonicalPath::from_mcp_literal(path).unwrap(),
                    false,
                    false
                )
                .is_ok(),
                allowed
            );
        }
    }

    // Both specialist editors use durable IDs or explicit rules, even
    // when the mounted description has changed since the grant.
    let mut auth = test_auth_user(&f.owner);
    auth.session_id = Some(person.sid);
    let Json(options) = assistant_team::agent_operations(
        State(f.state.clone()),
        auth.clone(),
        Path(writer.id.clone()),
    )
    .await
    .unwrap();
    for service in [&stored, &custom] {
        let option = options.iter().find(|o| &o.service_id == service).unwrap();
        let (chat, failed) = Box::pin(assistant_team::execute_tool(
            &f.state,
            &f.chat,
            "nyxid__get_agent_operations",
            &json!({"subagent":"writer","service_id":service}),
        ))
        .await;
        assert!(!failed, "{chat}");
        let row = &chat["services"][0];
        assert_eq!(row["endpoint_ids"], json!(option.endpoint_ids));
        assert_eq!(row["rules"], json!(option.rules));
        let selection = json!({"endpoint_ids":option.endpoint_ids, "rules":option.rules, "expected_revision":option.revision});
        if service == &stored {
            assert_eq!(option.endpoint_ids, std::slice::from_ref(&stable_id));
            let (saved, failed) = Box::pin(assistant_team::execute_tool(
                &f.state,
                &f.chat,
                "nyxid__set_agent_operations",
                &json!({"subagent":"writer","service_id":service,"selection":selection}),
            ))
            .await;
            assert!(!failed, "{saved}");
            assert_eq!(saved["revision"], 2);
        } else {
            assert!(option.allows_explicit_rules && option.operations.is_empty());
            assert_eq!(option.rules[0].path_template, "/reports/{id}");
            let Json(saved) = Box::pin(assistant_team::set_agent_operations_http(
                State(f.state.clone()),
                auth.clone(),
                Path((writer.id.clone(), service.clone())),
                Ok(Json(selection)),
            ))
            .await
            .unwrap();
            assert_eq!(saved["revision"], 2);
        }
    }
}

#[tokio::test]
async fn revise_refuses_an_ambiguous_alias_then_seals_the_unique_name() {
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let (stored, _) = catalog(&f).await;
    // 'edit' names the mounted GET and the published POST at the same path.
    publish(
        &f,
        json!({"/reports/{id}":{"get":{"operationId":"edit"},"post":{"operationId":"write_report"}}}),
    );
    let detail = propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"service_id":stored}),
    )
    .await
    .unwrap();
    let operations = detail["services"][0]["operations"].as_array().unwrap();
    assert_eq!(operations.len(), 2);
    let record = draft(&f).await;
    let id = proposal_id(&record);
    let mut args = json!({"plan":plan(&f.chat.agent_id),"version":1,"digest":record["digest"],"proposal_id":id});
    args["plan"]["agents"][1]["services"] = json!([{"id":stored,"endpoint_ids":["edit"]}]);
    let (error, failed) = tool(&f.state, &f.chat, "revise_workspace", &args)
        .await
        .unwrap();
    assert!(
        failed && error["reason"] == "ambiguous_operation",
        "{error}"
    );
    assert_eq!(error["path"], "agents[1].services[0].endpoint_ids[0]");
    let fix = error["fix"].as_str().unwrap();
    for operation in operations {
        assert!(fix.contains(operation["id"].as_str().unwrap()));
        assert!(fix.contains(&format!(
            "{} /reports/{{id}}",
            operation["method"].as_str().unwrap()
        )));
    }
    args["plan"]["agents"][1]["services"][0]["endpoint_ids"] = json!(["catalog_name"]);
    let revised = propose(&f.state, &f.chat, "revise_workspace", &args)
        .await
        .unwrap();
    assert_eq!(revised["version"], 2);
    let card = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(
        card["plan"]["agents"][1]["services"][0]["endpoint_ids"],
        json!([get(&detail, &stored, "/reports/{id}")])
    );
}

#[tokio::test]
async fn one_unsupported_operation_identifies_its_index_and_leaves_the_draft_unchanged() {
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let (stored, _) = catalog(&f).await;
    let custom = mount(&f, "custom", None, SPEC).await;
    publish(
        &f,
        json!({"/reports/{id}":{"get":{}}, "/files/{name}.json":{"get":{}}, "/extra":{"get":{}}}),
    );
    let page = human(&f.state, person, "", Request::Inventory)
        .await
        .unwrap();
    let record = draft(&f).await;
    let proposal = proposal_id(&record);
    let mut p = plan(&f.chat.agent_id);
    for (service, path, reason) in [
        (&custom, "/files/{name}.json", "unsupported_operation"),
        (&stored, "/extra", "unmatched_operation"),
    ] {
        let good = get(&page, service, "/reports/{id}");
        let bad = get(&page, service, path);
        p["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":[good,bad]}]);
        let args = json!({"plan":p,"version":1,"digest":record["digest"],"proposal_id":proposal});
        let (error, failed) = tool(&f.state, &f.chat, "revise_workspace", &args)
            .await
            .unwrap();
        assert!(failed);
        assert_eq!(error["path"], "agents[1].services[0].endpoint_ids[1]");
        assert_eq!(error["reason"], reason);
        assert!(error["fix"].as_str().unwrap().contains("Remove this ID"));
        assert!(!error.to_string().contains(bad.as_str().unwrap()));
        let mut auth = test_auth_user(&f.owner);
        auth.session_id = Some(person.sid);
        let body = json!({"plan":p,"version":1,"digest":record["digest"]});
        let response = assistant_workspaces::edit_proposal(
            State(f.state.clone()),
            auth,
            Path(proposal.into()),
            Ok(Json(serde_json::value::to_raw_value(&body).unwrap())),
        )
        .await;
        assert_eq!(response.status(), 400);
        let http: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 2048).await.unwrap()).unwrap();
        for key in ["path", "reason", "fix"] {
            assert_eq!(http[key], error[key]);
        }
        p["agents"][1]["services"][0]["endpoint_ids"] = json!([good]);
    }
    let revised = propose(
        &f.state,
        &f.chat,
        "revise_workspace",
        &json!({"plan":p,"version":1,"digest":record["digest"],"proposal_id":proposal}),
    )
    .await
    .unwrap();
    let edited = human(&f.state, person, proposal, edit(&revised, p.clone()))
        .await
        .unwrap();
    assert_eq!(edited["version"], 3);
    assert_eq!(
        edited["plan"]["agents"][1]["services"],
        p["agents"][1]["services"]
    );
}

#[tokio::test]
async fn changed_mounted_contract_under_the_same_operation_id_blocks_creation() {
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let service = mount(&f, "custom", None, SPEC).await;
    publish(&f, json!({"/reports":{"get":{"operationId":"list"}}}));
    let page = human(&f.state, person, "", Request::Inventory)
        .await
        .unwrap();
    let id = get(&page, &service, "/reports");
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":["list"]}]);
    let card = Box::pin(reviewed(&f, person, &p)).await;
    assert_eq!(
        card["plan"]["agents"][1]["services"][0]["endpoint_ids"],
        json!([id])
    );
    let proposal = proposal_id(&card);
    for (path, operation) in [
        ("/private", json!({"operationId":"list"})),
        (
            "/reports",
            json!({"operationId":"list","parameters":[{"name":"filter","in":"query","schema":{"type":"string"}}]}),
        ),
    ] {
        publish(&f, json!({(path):{"get":operation}}));
        let page = human(&f.state, person, "", Request::Inventory)
            .await
            .unwrap();
        assert_eq!(get(&page, &service, path), id);
        let stale = human(&f.state, person, proposal, Request::Read(None))
            .await
            .unwrap();
        assert_eq!(stale["needs_review"], true);
        assert_eq!(
            stale["agents"][1]["added"]["services"][0]["operations"][0]["path"],
            "/reports"
        );
        assert_eq!(
            human(&f.state, person, proposal, creation(&card, false))
                .await
                .unwrap_err(),
            Error::Changed
        );
    }
    assert!(records.lock().unwrap().writes.is_empty());
    assert!(
        store::current(&f.state.db, &f.owner, proposal)
            .await
            .unwrap()
            .creation
            .is_none()
    );
}

#[tokio::test]
async fn hosted_github_mount_limits_an_existing_specialist_and_its_home_key() {
    use crate::services::{assistant_team_service as team, catalog_spec_sync};
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let db = &f.state.db;
    let (agent, home) = team::create_specialist(
        db,
        &f.state.encryption_keys,
        &f.owner,
        team::CreateRequest {
            name: "copy".into(),
            description: "Write".into(),
            display_name: None,
            persona: None,
            machines: None,
            logins: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "api-github".into();
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let service = mount(
        &f,
        "github",
        Some(&catalog.id),
        "https://api.example.com/api/v1/catalog-specs/github/openapi.json",
    )
    .await;
    catalog_spec_sync::sync_seeded_service_endpoints(db)
        .await
        .unwrap();
    let page = human(&f.state, person, "", Request::Inventory)
        .await
        .unwrap();
    let id = get(&page, &service, "/user");
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1] = json!({"kind":"specialist","ref":"writer","id":agent.id,"job":"Write",
        "services":[{"id":service,"endpoint_ids":[id]}]});
    let card = Box::pin(reviewed(&f, person, &p)).await;
    let writer = Box::pin(install(&f, person, &card)).await;
    assert_eq!(writer.id, agent.id);
    let key = db
        .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":home.credential_api_key_id})
        .await
        .unwrap()
        .unwrap();
    let ops = &key.assistant_operation_scopes[&service].operations;
    assert_eq!(ops.len(), 1);
    let row = db
        .collection::<service_endpoint::ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .find_one(doc! {"service_id":catalog.id,"path":"/user","method":"GET"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ops[0].endpoint_id.as_ref(), Some(&row.id));
    assert_eq!(key.assistant_operation_scopes, writer.operation_scopes);
}

#[tokio::test]
async fn first_github_draft_by_name_grants_exactly_two_operations() {
    use crate::services::{assistant_team_service as team, catalog_spec_sync, mcp_service};
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let db = &f.state.db;
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "api-github".into();
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let service = mount(
        &f,
        "github",
        Some(&catalog.id),
        "https://api.example.com/api/v1/catalog-specs/github/openapi.json",
    )
    .await;
    catalog_spec_sync::sync_seeded_service_endpoints(db)
        .await
        .unwrap();
    let (inventory, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__inspect_workspace_setup",
        &json!({}),
    ))
    .await;
    assert!(!failed && inventory["complete"] == true, "{inventory}");
    let names = inventory["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == service)
        .unwrap()["operations"]
        .as_array()
        .unwrap();
    // Later overlays add more operations. Exercise the entire live overlay.
    assert!(names.len() >= 75, "{}", names.len());
    let wanted = ["list_repo_issues", "list_pull_requests"];
    for name in wanted {
        assert!(names.contains(&json!(name)));
    }
    assert!(names.iter().all(Value::is_string));
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":wanted}]);
    let (proposal, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__draft_workspace",
        &json!({"plan":p}),
    ))
    .await;
    assert!(!failed, "{proposal}");
    let id = proposal_id(&proposal);
    let mut card = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    let entries = &card["agents"][1]["added"]["services"][0]["operations"];
    let selection = &card["plan"]["agents"][1]["services"][0]["endpoint_ids"];
    for (i, name) in wanted.iter().enumerate() {
        assert!(selection[i].as_str().unwrap().starts_with("op_"));
        assert!(
            entries
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == *name && e["id"] == selection[i])
        );
    }
    for agent in ["chief", "writer"] {
        card = human(&f.state, person, id, confirm(&proposal, agent))
            .await
            .unwrap();
    }
    let specialist = Box::pin(install(&f, person, &card)).await;
    let key = home_key(&f, &specialist).await;
    assert_eq!(specialist.grants.service_ids, [service.as_str()]);
    assert_eq!(key.assistant_operation_scopes, specialist.operation_scopes);
    assert_eq!(key.assistant_operation_scopes[&service].operations.len(), 2);
    let catalog = team::grant_catalog(
        db,
        &f.state.node_ws_manager,
        &f.owner,
        mcp_service::ServiceScope::WorkspaceSetup,
        &[],
    )
    .await
    .unwrap();
    let github = catalog.iter().find(|s| s.service_id == service).unwrap();
    assert_eq!(github.endpoints.len(), names.len());
    for op in &github.endpoints {
        let allowed = wanted.contains(&op.name.as_str());
        assert_eq!(
            scopes::endpoint_visible(&specialist.operation_scopes, github, op),
            allowed,
            "{}",
            op.name
        );
        let path = op
            .path
            .split('/')
            .map(|s| if s.contains('{') { "sample" } else { s })
            .collect::<Vec<_>>()
            .join("/");
        assert_eq!(
            scopes::authorize(
                &key.assistant_operation_scopes,
                &service,
                None,
                None,
                &op.method,
                &CanonicalPath::from_mcp_literal(&path).unwrap(),
                false,
                false
            )
            .is_ok(),
            allowed,
            "{}",
            op.name
        );
    }
}

async fn home_key(
    f: &fixtures::Fixture,
    agent: &assistant_agent::AssistantAgent,
) -> api_key::ApiKey {
    let home = f
        .state
        .db
        .collection::<assistant_conversation::AssistantConversation>(
            assistant_conversation::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":agent.home_conversation_id.as_ref().unwrap()})
        .await
        .unwrap()
        .unwrap();
    f.state
        .db
        .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":home.credential_api_key_id})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn scoped_spawn_grant_and_changed_retry_use_one_exact_owner_card() {
    use crate::models::{assistant_acknowledgement as cards, assistant_settings::AccessMode};
    use crate::services::{
        assistant_acknowledgement_service as acks, assistant_settings_service as settings,
        assistant_team_service as team,
    };
    let _guard = api_docs_service::SpecCacheTestGuard::acquire();
    let (f, _) = fixture().await;
    let db = &f.state.db;
    settings::update(
        db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (stored, stable) = catalog(&f).await;
    let custom = mount(&f, "custom", None, SPEC).await;
    publish(
        &f,
        json!({"/reports/{id}":{"get":{"operationId":"read_report"}}, "/other":{"post":{"operationId":"create_report"}}}),
    );
    let spawn = "nyxid__spawn_subagent";
    let grant = "nyxid__grant_subagent";
    let mut create = json!({"name":"reporter","description":"Read reports",
        "services":[{"id":stored,"endpoint_ids":["read_report"]}]});
    let mut add =
        json!({"subagent":"reporter","services":[{"id":custom,"endpoint_ids":["read_report"]}]});
    for (tool, args) in [(spawn, &mut create), (grant, &mut add)] {
        let (ask, failed) =
            Box::pin(assistant_team::execute_tool(&f.state, &f.chat, tool, args)).await;
        assert!(
            failed && ask["error"] == "acknowledgement_required",
            "{ask}"
        );
        let id = ask["acknowledgement_id"].as_str().unwrap();
        let card = db
            .collection::<Document>(cards::COLLECTION_NAME)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap();
        let summary = card.get_str("summary").unwrap();
        assert!(summary.contains("Read report") && !summary.contains("read_report"));
        let display = card
            .get_document("confirmation")
            .unwrap()
            .get_document("presentation")
            .unwrap();
        assert!(
            display
                .get_array("identifiers")
                .unwrap()
                .iter()
                .any(|entry| entry.as_str() == args["services"][0]["id"].as_str())
        );
        if tool == grant {
            assert!(summary.starts_with("Give reporter more access\n"));
        }
        acks::decide(db, &f.owner, &f.row.id, id, true)
            .await
            .unwrap();
        args["acknowledgement_id"] = json!(id);
        settings::update(
            db,
            &f.owner,
            settings::Update {
                access_mode: Some(AccessMode::Autopilot),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut wider = args.clone();
        wider["services"] = json!([args["services"][0]["id"]]);
        let (refusal, failed) = Box::pin(assistant_team::execute_tool(
            &f.state, &f.chat, tool, &wider,
        ))
        .await;
        assert!(
            failed && refusal["error"] == "acknowledgement_invalid",
            "{refusal}"
        );
        if tool == spawn {
            // A matching stored ID is the exact same selection on retry.
            args["services"][0]["endpoint_ids"] = json!([stable]);
        }
        let (answer, failed) =
            Box::pin(assistant_team::execute_tool(&f.state, &f.chat, tool, args)).await;
        assert!(!failed, "{answer}");
        let agent = team::live_specialist(db, &f.owner, "reporter")
            .await
            .unwrap();
        let key = home_key(&f, &agent).await;
        assert_eq!(key.assistant_operation_scopes, agent.operation_scopes);
        assert_eq!(
            agent.operation_scopes[&stored].operations[0]
                .endpoint_id
                .as_ref(),
            Some(&stable)
        );
        settings::update(
            db,
            &f.owner,
            settings::Update {
                access_mode: Some(AccessMode::Nyxmode),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        if tool == grant {
            assert_eq!(agent.operation_scopes[&custom].operations.len(), 1);
        }
    }
    let edit = json!({"subagent":"reporter","service_id":custom,
        "selection":{"expected_revision":1,"endpoint_ids":["read_report"]}});
    let (saved, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__set_agent_operations",
        &edit,
    ))
    .await;
    assert!(!failed, "{saved}");
    assert_eq!(saved["revision"], 2);
    let first = fixtures::connected(db, &f.owner, "notes", "https://notes.example.com").await;
    let mut mixed = json!({"subagent":"reporter","services":["notes",{"id":custom,"endpoint_ids":["read_report"]}]});
    let (ask, failed) = Box::pin(assistant_team::execute_tool(
        &f.state, &f.chat, grant, &mixed,
    ))
    .await;
    assert!(
        failed && ask["error"] == "acknowledgement_required",
        "{ask}"
    );
    let id = ask["acknowledgement_id"].as_str().unwrap();
    acks::decide(db, &f.owner, &f.row.id, id, true)
        .await
        .unwrap();
    mixed["acknowledgement_id"] = json!(id);
    db.collection::<Document>(user_service::COLLECTION_NAME)
        .update_one(doc! {"_id":first}, doc! {"$set":{"slug":"previous-notes"}})
        .await
        .unwrap();
    fixtures::connected(db, &f.owner, "notes", "https://next.example.com").await;
    let (refusal, failed) = Box::pin(assistant_team::execute_tool(
        &f.state, &f.chat, grant, &mixed,
    ))
    .await;
    assert!(
        failed && refusal["error"] == "acknowledgement_invalid",
        "{refusal}"
    );
    let mut widen = json!({"subagent":"reporter","services":[{"id":custom,"endpoint_ids":["read_report","create_report"]}]});
    let (ask, failed) = Box::pin(assistant_team::execute_tool(
        &f.state, &f.chat, grant, &widen,
    ))
    .await;
    assert!(
        failed && ask["error"] == "acknowledgement_required",
        "{ask}"
    );
    let id = ask["acknowledgement_id"].as_str().unwrap();
    acks::decide(db, &f.owner, &f.row.id, id, true)
        .await
        .unwrap();
    widen["acknowledgement_id"] = json!(id);
    publish(
        &f,
        json!({"/reports/{id}":{"get":{"operationId":"read_report"}}, "/private":{"post":{"operationId":"create_report"}}}),
    );
    let (answer, failed) = Box::pin(assistant_team::execute_tool(
        &f.state, &f.chat, grant, &widen,
    ))
    .await;
    assert!(
        failed && answer["error"] == "acknowledgement_invalid",
        "{answer}"
    );
    let agent = team::live_specialist(db, &f.owner, "reporter")
        .await
        .unwrap();
    assert_eq!(agent.operation_scopes[&custom].operations.len(), 1);
    assert_eq!(
        home_key(&f, &agent).await.assistant_operation_scopes,
        agent.operation_scopes
    );
}

#[tokio::test]
async fn stored_grant_rejects_partial_selections_and_records_full_access_receipt() {
    use crate::models::{assistant_acknowledgement as cards, assistant_settings::AccessMode};
    use crate::services::{assistant_settings_service as settings, assistant_team_service as team};
    let (f, _) = fixture().await;
    let db = &f.state.db;
    settings::update(
        db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (service, stable) = catalog(&f).await;
    // Use the stored catalog directly.
    let instance = db
        .collection::<Document>(user_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&service})
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>(user_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":instance.get_str("endpoint_id").unwrap()},
            doc! {"$unset":{"openapi_spec_url":1}},
        )
        .await
        .unwrap();
    let (answer, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__spawn_subagent",
        &json!({"name":"reader","description":"Read reports"}),
    ))
    .await;
    assert!(!failed, "{answer}");
    let tool = "nyxid__grant_subagent";
    let grant =
        |ids: Value| json!({"subagent":"reader","services":[{"id":service,"endpoint_ids":ids}]});
    for ids in [
        json!([]),
        json!(["catalog_name", "catalg_name"]),
        json!(["catalog_name", stable]),
    ] {
        let (error, failed) = Box::pin(assistant_team::execute_tool(
            &f.state,
            &f.chat,
            tool,
            &grant(ids.clone()),
        ))
        .await;
        assert!(
            failed && error.get("acknowledgement_id").is_none(),
            "{error}"
        );
        if ids[1] == "catalg_name" {
            assert!(error["message"].as_str().unwrap().contains("catalog_name"));
            assert!(!error.to_string().contains("catalg_name"));
        }
    }
    let before = team::live_specialist(db, &f.owner, "reader").await.unwrap();
    assert!(before.grants.service_ids.is_empty());
    let (answer, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        tool,
        &grant(json!(["catalog_name"])),
    ))
    .await;
    assert!(!failed, "{answer}");
    let agent = team::live_specialist(db, &f.owner, "reader").await.unwrap();
    assert_eq!(agent.operation_scopes[&service].operations.len(), 1);
    assert_eq!(
        agent.operation_scopes[&service].operations[0]
            .endpoint_id
            .as_ref(),
        Some(&stable)
    );
    assert_eq!(
        home_key(&f, &agent).await.assistant_operation_scopes,
        agent.operation_scopes
    );
    let receipt = db
        .collection::<Document>(cards::COLLECTION_NAME)
        .find_one(doc! {"tool_name":tool,"decided_by":"access_mode"})
        .await
        .unwrap()
        .unwrap();
    assert!(receipt.get_str("summary").unwrap().contains("Catalog name"));

    // A restricted regrant may extend the set without removing input limits
    // on the existing read. Exercise remapping the name used as an input key.
    let limit = json!({"query":{"lang":{"required":true,"rule":{"type":"exact","value":"en"}}}});
    let (saved, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__set_agent_operations",
        &json!({"subagent":"reader","service_id":service,"selection":{"expected_revision":1,
             "endpoint_ids":["catalog_name"],"inputs":{"catalog_name":limit}}}),
    ))
    .await;
    assert!(!failed && saved["revision"] == 2, "{saved}");
    let reader = team::live_specialist(db, &f.owner, "reader").await.unwrap();
    let mut selection = json!({"expected_revision":2,"endpoint_ids":["catalog_name"]});
    scopes::normalize_edit(
        db,
        &f.state.node_ws_manager,
        &f.owner,
        &reader,
        &service,
        &mut selection,
    )
    .await
    .unwrap();
    let selection = scopes::parse_selection_value(selection).unwrap();
    let endpoints = db.collection::<Document>(service_endpoint::COLLECTION_NAME);
    endpoints
        .update_one(doc! {"_id":&stable}, doc! {"$set":{"path":"/different"}})
        .await
        .unwrap();
    assert!(
        scopes::set(db, &f.owner, &reader.id, &service, &selection, true)
            .await
            .is_err()
    );
    endpoints
        .update_one(doc! {"_id":&stable}, doc! {"$set":{"path":"/reports/{id}"}})
        .await
        .unwrap();
    let saved = &reader.operation_scopes[&service].operations[0];
    assert!(saved.inputs.is_some());
    let (added, failed) = Box::pin(assistant_team::execute_tool(
        &f.state,
        &f.chat,
        tool,
        &grant(json!(["catalog_name", "edit"])),
    ))
    .await;
    assert!(!failed, "{added}");
    let reader = team::live_specialist(db, &f.owner, "reader").await.unwrap();
    assert_eq!(reader.operation_scope_revisions[&service], 3);
    assert_eq!(reader.operation_scopes[&service].operations.len(), 2);
    assert!(reader.operation_scopes[&service].operations.contains(saved));
    assert_eq!(
        home_key(&f, &reader).await.assistant_operation_scopes,
        reader.operation_scopes
    );
}

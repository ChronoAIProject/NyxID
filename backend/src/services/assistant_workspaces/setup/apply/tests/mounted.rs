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

fn publish(f: &fixtures::Fixture, paths: Value) {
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

async fn catalog(f: &fixtures::Fixture) -> (String, String) {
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
    let chat = propose(&f.state, &f.chat, "inspect_workspace_setup", &json!({}))
        .await
        .unwrap();
    let page = human(&f.state, person, "", Request::Inventory)
        .await
        .unwrap();
    let id = get(&chat, &stored, "/reports/{id}");
    assert_eq!(id, get(&page, &custom, "/reports/{id}"));
    assert_ne!(id, stable_id);
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] =
        json!([{"id":stored,"endpoint_ids":[id]}, {"id":custom,"endpoint_ids":[id]}]);
    let card = Box::pin(reviewed(&f, person, &p)).await;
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
    p["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":[id]}]);
    let card = Box::pin(reviewed(&f, person, &p)).await;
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

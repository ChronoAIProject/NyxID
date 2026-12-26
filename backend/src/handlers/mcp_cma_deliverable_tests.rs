//! CMA owns its OpenAPI document. Check discovery independently from the
//! handoff that starts when a CMA download response reaches an owner turn.
use super::*;
use crate::{
    models::assistant_agent::AgentGrants,
    services::{
        api_docs_service::{SpecCacheTestGuard, cache_test_spec},
        assistant_authority_tests::direct_fixture,
        assistant_nyxagent, assistant_settings_service, assistant_team_service as team,
        assistant_tool_files,
    },
    test_utils::{test_user_endpoint, test_user_service},
};
use sha2::{Digest, Sha256};
use wiremock::matchers::query_param;

const LIST: &str = "/api/v1/agents/{id}/answers/{answer_id}/deliverables";
const DOWNLOAD: &str =
    "/api/v1/agents/{id}/answers/{answer_id}/deliverables/{delivery_id}/download";
const LIST_TOOL: &str = "cma__get_api_v1_agents_by_id_answers_by_answer_id_deliverables";
const DOWNLOAD_TOOL: &str =
    "cma__get_api_v1_agents_by_id_answers_by_answer_id_deliverables_by_delivery_id_download";

fn cma_spec() -> Value {
    let mut spec = json!({"openapi":"3.1.0", "paths":{}});
    for (route, tool, names, media) in [
        (LIST, LIST_TOOL, vec!["id", "answer_id"], "application/json"),
        (
            DOWNLOAD,
            DOWNLOAD_TOOL,
            vec!["id", "answer_id", "delivery_id"],
            "application/octet-stream",
        ),
    ] {
        let parameters = names
            .iter()
            .map(|name| {
                json!({
                    "name":name, "in":"path", "required":true, "schema":{"type":"string"}
                })
            })
            .collect::<Vec<_>>();
        spec["paths"][route]["get"] = json!({
            "operationId":tool.strip_prefix("cma__").unwrap(), "parameters":parameters,
            "responses":{"200":{"description":"OK","content":{media:{}}}}
        });
    }
    spec
}

async fn connection(f: &Fixture, slug: &str, catalog: &DownstreamService) -> String {
    let db = &f.state.db;
    let endpoint = Uuid::new_v4().to_string();
    let id = Uuid::new_v4().to_string();
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(catalog)
        .await
        .unwrap();
    db.collection(crate::models::user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            &endpoint,
            &f.owner,
            slug,
            &catalog.base_url,
            catalog.openapi_spec_url.as_deref(),
            Some(&catalog.id),
        ))
        .await
        .unwrap();
    let mut instance = test_user_service(&id, &f.owner, slug, &endpoint, Some(&catalog.id), None);
    instance.identity_propagation_mode = catalog.identity_propagation_mode.clone();
    instance.identity_jwt_audience = catalog.identity_jwt_audience.clone();
    instance.delegation_token_scope = catalog.delegation_token_scope.clone();
    db.collection(crate::models::user_service::COLLECTION_NAME)
        .insert_one(instance)
        .await
        .unwrap();
    id
}

async fn invoke(f: &Fixture, auth: &McpAuthContext, name: &str, args: Value) -> Value {
    rpc(
        f,
        auth,
        "tools/call",
        Some(json!({"name":name,"arguments":args})),
    )
    .await
}

async fn cma_connection(f: &Fixture, cma: &MockServer) -> (String, String) {
    let spec_url = "https://cma.example/agent-manager/openapi.json";
    let catalog = DownstreamService {
        id: Uuid::new_v4().to_string(),
        slug: "cma".into(),
        identity_propagation_mode: "jwt".into(),
        identity_jwt_audience: Some("cma-deliverable-test".into()),
        identity_token_issuer: None,
        base_url: cma.uri(),
        openapi_spec_url: Some(spec_url.into()),
        ..downstream_service::test_helpers::dummy_service()
    };
    let source = connection(f, "cma", &catalog).await;
    cache_test_spec(spec_url, Some(&f.owner), cma_spec());
    (source, catalog.id)
}

#[tokio::test]
async fn raw_attachment_specialist_discovers_granted_cma_deliverable_reads() {
    let f = Box::pin(direct_fixture("cma_deliverable_reads")).await;
    let _cache = SpecCacheTestGuard::acquire();
    let cma = MockServer::start().await;
    let (source, _) = cma_connection(&f, &cma).await;
    let auth = authenticate(&f).await;
    let denied = invoke(
        &f,
        &auth,
        LIST_TOOL,
        json!({"id":"agt_test","answer_id":"event:42"}),
    )
    .await;
    assert_error(&denied);
    assert!(cma.received_requests().await.unwrap().is_empty());

    team::set_grants(
        &f.state.db,
        &f.owner,
        &f.chat.agent_id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![source.clone()],
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let auth = authenticate(&f).await;
    let service = load_all_services_for_meta_tools(&f.state, &auth)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.service_id == source)
        .unwrap();
    for (tool, path) in [(LIST_TOOL, LIST), (DOWNLOAD_TOOL, DOWNLOAD)] {
        let endpoint = service
            .endpoints
            .iter()
            .find(|ep| ep.name == tool.strip_prefix("cma__").unwrap())
            .unwrap();
        assert_eq!(endpoint.method, "GET");
        assert_eq!(endpoint.path, path);
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_cma_download_response_reaches_drive_with_source_digest() {
    let f = Box::pin(direct_fixture("cma_deliverable_capture")).await;
    let _budget = uploads::byte_budget::test_guard().await;
    let cma = MockServer::start().await;
    let drive = MockServer::start().await;
    let destination = drive_connection(&f, &drive).await;
    let (bytes, list_path) = mock_deliverable(&cma, &drive).await;

    grant_file_services(&f, vec![destination]).await;
    let auth = authenticate(&f).await;
    let client = reqwest::Client::new();
    let list_url = format!("{}{list_path}", cma.uri());
    let list: Value = client
        .get(&list_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let item = &list["items"][0];
    let id = item["id"].as_str().unwrap();
    let download = client
        .get(format!("{list_url}/{id}/download"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let status = download.status().as_u16();
    let headers = download.headers().clone();
    let body = download.bytes().await.unwrap();
    let reservation = assistant_tool_files::reserve().await.unwrap();
    let captured = assistant_tool_files::response_text(
        &f.state.db,
        &f.state.encryption_keys,
        auth.chat.as_ref().unwrap(),
        status,
        headers["content-type"].to_str().unwrap(),
        Some(headers["content-disposition"].to_str().unwrap()),
        "download",
        None,
        &body,
    )
    .await
    .unwrap();
    drop(reservation);
    let handle: Value = serde_json::from_str(captured.lines().next().unwrap()).unwrap();
    assert_drive_handoff(&f, &auth, &drive, &handle, item, &bytes).await;
    f.state.db.drop().await.unwrap();
}

async fn drive_connection(f: &Fixture, drive: &MockServer) -> String {
    let catalog = DownstreamService {
        id: Uuid::new_v4().to_string(),
        slug: "api-google-drive".into(),
        created_by: "system".into(),
        base_url: drive.uri(),
        ..downstream_service::test_helpers::dummy_service()
    };
    let destination = connection(f, "drive", &catalog).await;
    let spec = catalog_spec_registry::spec_for_slug(&catalog.slug).unwrap();
    let upload = catalog_spec_sync::destination_endpoint_inputs(&catalog, &spec)
        .unwrap()
        .into_iter()
        .find(|row| row.name == "drive_upload_file_content")
        .unwrap();
    f.state
        .db
        .collection(service_endpoint::COLLECTION_NAME)
        .insert_one(service_endpoint_service::endpoint_from_input(
            &catalog.id,
            upload,
            PublicationState::Published,
        ))
        .await
        .unwrap();

    destination
}

async fn mock_deliverable(cma: &MockServer, drive: &MockServer) -> (Vec<u8>, &'static str) {
    let bytes = format!(
        "account,amount\r\n{}",
        "receivables,100.25\r\n".repeat(5_000)
    )
    .into_bytes();
    let digest = hex::encode(Sha256::digest(&bytes));
    let delivery = format!("delivery_{}", "a".repeat(64));
    let list_path = "/api/v1/agents/agt_test/answers/event%3A42/deliverables";
    Mock::given(method("GET"))
        .and(path(list_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"agent_id":"agt_test","answer_id":"event:42","turn_sequence":5,
            "items":[{"id":delivery,"status":"unchecked","reference":{"agent_id":"agt_test",
            "resource":{"kind":"live_file","path":"cma/out/ledger.csv"},"name":"ledger.csv",
            "media_type":"application/octet-stream","size_bytes":bytes.len(),"sha256":digest}}]}),
        ))
        .expect(1)
        .mount(cma)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{list_path}/{delivery}/download")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(bytes.clone())
                .insert_header("Content-Type", "application/octet-stream")
                .insert_header(
                    "Content-Disposition",
                    format!("attachment; filename=\"file-{digest}\"; filename*=UTF-8''ledger.csv"),
                )
                .insert_header("ETag", format!("\"{digest}\"")),
        )
        .expect(1)
        .mount(cma)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/upload/drive/v3/files/test-ledger"))
        .and(query_param("uploadType", "media"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"test-ledger"})))
        .expect(1)
        .mount(drive)
        .await;

    (bytes, list_path)
}

async fn grant_file_services(f: &Fixture, services: Vec<String>) {
    team::set_grants(
        &f.state.db,
        &f.owner,
        &f.chat.agent_id,
        team::GrantChange::Add(AgentGrants {
            service_ids: services,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        assistant_settings_service::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn assert_drive_handoff(
    f: &Fixture,
    auth: &McpAuthContext,
    drive: &MockServer,
    handle: &Value,
    item: &Value,
    bytes: &[u8],
) {
    assert_eq!(handle["name"], "ledger.csv");
    assert_eq!(handle["size"], bytes.len());
    let id = handle["attachment_id"].as_str().unwrap();
    let turn = assistant_nyxagent::get(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap()
        .active_turn
        .unwrap();
    let attachment = turn.attachments.iter().find(|a| a.id == id).unwrap();
    assert_eq!(attachment.origin, "tool");
    assert_eq!(attachment.chat_delivery, Some(false));
    let sent = invoke(
        f,
        auth,
        "drive__drive_upload_file_content",
        json!({
            "fileId":"test-ledger","uploadType":"media","attachment_id":id
        }),
    )
    .await;
    assert_eq!(sent["result"]["isError"], false, "{sent}");
    let requests = drive.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body.as_slice(), bytes);
    assert_eq!(
        item["reference"]["sha256"],
        hex::encode(Sha256::digest(&requests[0].body))
    );
}

#[tokio::test]
async fn raw_attachment_scoped_cma_answer_deliverable_reaches_drive_with_source_digest() {
    let f = Box::pin(direct_fixture("cma_scoped_deliverable")).await;
    let _budget = uploads::byte_budget::test_guard().await;
    let _cache = SpecCacheTestGuard::acquire();
    let cma = MockServer::start().await;
    let drive = MockServer::start().await;
    let (source, catalog) = cma_connection(&f, &cma).await;
    let destination = drive_connection(&f, &drive).await;
    let (bytes, _) = mock_deliverable(&cma, &drive).await;
    grant_file_services(&f, vec![source.clone(), destination]).await;
    let operation = |route: &str| {
        doc! {
            "rule": {"method":"GET", "path_template":route},
            "inputs": {"path":{"answer_id":{"type":"exact", "value":"event:42"}}},
        }
    };
    let scope = doc! {
        "revision": 1_i64, "catalog_service_id":catalog,
        "operations":[operation(LIST), operation(DOWNLOAD)],
    };
    f.state
        .db
        .collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id":&f.chat.api_key_id},
            doc! {"$set":{"assistant_operation_scopes":{source:scope}}},
        )
        .await
        .unwrap();
    let auth = authenticate(&f).await;
    let denied = invoke(
        &f,
        &auth,
        LIST_TOOL,
        json!({"id":"agt_test","answer_id":"event:43"}),
    )
    .await;
    assert_error(&denied);
    assert!(cma.received_requests().await.unwrap().is_empty());
    let args = json!({"id":"agt_test","answer_id":"event:42"});
    let listed = invoke(&f, &auth, LIST_TOOL, args.clone()).await;
    assert_eq!(listed["result"]["isError"], false, "{listed}");
    let list = payload(&listed);
    let item = &list["items"][0];
    let mut args = args;
    args["delivery_id"] = item["id"].clone();
    let downloaded = invoke(&f, &auth, DOWNLOAD_TOOL, args).await;
    assert_eq!(downloaded["result"]["isError"], false, "{downloaded}");
    let handle: Value = serde_json::from_str(text(&downloaded).lines().next().unwrap()).unwrap();
    assert_drive_handoff(&f, &auth, &drive, &handle, item, &bytes).await;
    f.state.db.drop().await.unwrap();
}

//! The reader uses one scoped OAuth connection for guarded field/record/media reads.
use super::*;
use futures::TryStreamExt;
use wiremock::matchers::header;

const OP: &str = "bitable_attachment_read";
const FIELD_PATH: &str = "/open-apis/bitable/v1/apps/app2586/tables/tbl2586/fields";
const RECORD_PATH: &str = "/open-apis/bitable/v1/apps/app2586/tables/tbl2586/records/rec2586";
const PRIVATE_FILENAME: &str = "Fictional Applicant.txt";
const FILE_TEXT: &str = "Synthetic resume. 技术栈与职责。";
const PROVISIONED_OAUTH_TOKEN: &str = "new-owner-oauth-test-token";

fn selectors() -> Value {
    json!({"app_token":"app2586","table_id":"tbl2586","record_id":"rec2586","field_id":"fld2586"})
}

async fn reader_fixture() -> BaseFixture {
    let mut u = setup("lark_record_read").await;
    let db = &u.f.state.db;
    // A provider-linked user access token, as created by the real OAuth flow.
    crate::services::provider_service::seed_default_providers(db, &u.f.state.encryption_keys)
        .await
        .unwrap();
    let provider = db
        .collection::<bson::Document>(crate::models::provider_config::COLLECTION_NAME)
        .find_one(doc! {"slug":"lark"})
        .await
        .unwrap()
        .unwrap();
    let provider_id = provider.get_str("_id").unwrap();
    db.collection::<bson::Document>("user_services")
        .update_one(
            doc! {"_id": &u.instance},
            doc! {"$set": {"auth_key_name": "Authorization"}},
        )
        .await
        .unwrap();
    db.collection::<bson::Document>(downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&u.catalog.id},
            doc! {"$set":{"provider_config_id":provider_id}},
        )
        .await
        .unwrap();
    db.collection::<bson::Document>("user_api_keys")
        .update_one(
            doc! {"user_id":&u.f.owner,"credential_type":"oauth2"},
            doc! {"$set":{"provider_config_id":provider_id}},
        )
        .await
        .unwrap();
    let overlay = catalog_spec_registry::spec_for_slug("api-lark").unwrap();
    let input = catalog_spec_sync::destination_endpoint_inputs(&u.catalog, &overlay)
        .unwrap()
        .into_iter()
        .find(|row| row.name == OP)
        .unwrap();
    u.endpoint = service_endpoint_service::endpoint_from_input(
        &u.catalog.id,
        input,
        PublicationState::Published,
    );
    db.collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .insert_one(&u.endpoint)
        .await
        .unwrap();
    writes(&u.f, false).await;
    u
}

async fn grant_reader(u: &BaseFixture) {
    let scope: crate::models::agent_operation_scope::AgentOperationScope = serde_json::from_value(json!({
        "revision":1,"catalog_service_id":u.catalog.id,
        "operations":[{"endpoint_id":u.endpoint.id,"rule":{"method":"GET","path_template":u.endpoint.path},
        "inputs":{"path":{"table_id":{"type":"exact","value":"tbl2586"}}}}]
    })).unwrap();
    let scopes =
        crate::models::agent_operation_scope::OperationScopes::from([(u.instance.clone(), scope)]);
    u.f.state
        .db
        .collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id":&u.f.chat.api_key_id},
            doc! {"$set":{"assistant_operation_scopes":bson::to_bson(&scopes).unwrap()}},
        )
        .await
        .unwrap();
}

async fn provisioned_reader_fixture() -> BaseFixture {
    use axum::{Json, extract::State};
    let mut u = reader_fixture().await;
    let db = &u.f.state.db;
    let hosted = "https://nyxid.test/api/v1/catalog-specs/lark/openapi.json";
    u.catalog.openapi_spec_url = Some(hosted.into());
    u.catalog.service_category = "internal".into();
    db.collection::<bson::Document>(downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&u.catalog.id},
            doc! {"$set":{"openapi_spec_url":hosted,"service_category":"internal"}},
        )
        .await
        .unwrap();
    u.catalog = db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&u.catalog.id})
        .await
        .unwrap()
        .unwrap();
    let provider_id = u.catalog.provider_config_id.as_ref().unwrap();
    let provider = db
        .collection::<crate::models::provider_config::ProviderConfig>(
            crate::models::provider_config::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":provider_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(provider.slug, "lark");
    assert_eq!(provider.provider_type, "oauth2");
    assert_eq!(provider.credential_mode, "user");
    assert_eq!(u.catalog.auth_method, "none");
    assert_eq!(
        db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .count_documents(doc! {"slug":"api-lark"})
            .await
            .unwrap(),
        1
    );
    // Mirror DEFAULT_SERVICE_SEEDS: Lark is provider-managed auth, whose
    // required provider link supplies bearer injection. The dummy catalog
    // alone is deliberately no-auth and cannot create an OAuth placeholder.
    let now = chrono::Utc::now();
    db.collection::<crate::models::service_provider_requirement::ServiceProviderRequirement>(
        crate::models::service_provider_requirement::COLLECTION_NAME,
    )
    .insert_one(
        crate::models::service_provider_requirement::ServiceProviderRequirement {
            id: Uuid::new_v4().to_string(),
            service_id: u.catalog.id.clone(),
            provider_config_id: provider_id.clone(),
            required: true,
            scopes: None,
            injection_method: "bearer".into(),
            injection_key: Some("Authorization".into()),
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();
    let previous_service = db
        .collection::<crate::models::user_service::UserService>("user_services")
        .find_one(doc! {"_id":&u.instance})
        .await
        .unwrap()
        .unwrap();
    let previous_key_id = previous_service.api_key_id.as_ref().unwrap();
    let credentials = db.collection::<crate::models::user_api_key::UserApiKey>("user_api_keys");
    let previous_key = credentials
        .find_one(doc! {"_id":previous_key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(previous_key.status, "active");
    let previous_raw = db
        .collection::<bson::Document>("user_api_keys")
        .find_one(doc! {"_id":previous_key_id})
        .await
        .unwrap()
        .unwrap();
    let before_keys = credentials
        .count_documents(doc! {"user_id":&u.f.owner})
        .await
        .unwrap();
    // Leave the original fixture connection separate; the new specialist can
    // access only the connection created by the public unified-key handler.
    db.collection::<bson::Document>("user_services")
        .update_one(
            doc! {"_id":&u.instance},
            doc! {"$set":{"slug":"legacy-fixture"}},
        )
        .await
        .unwrap();
    let request = serde_json::from_value(json!({
        "service_slug":"api-lark","slug":"receipts","label":"Disposable BYO Lark",
        "oauth_client_id":"synthetic-client","oauth_client_secret":"synthetic-secret"
    }))
    .unwrap();
    let Json(created) = crate::handlers::keys::create_key(
        State(u.f.state.clone()),
        crate::test_utils::test_auth_user(&u.f.owner),
        crate::telemetry::TelemetryContext::default(),
        crate::handlers::creation::Creation::unkeyed(request),
    )
    .await
    .unwrap();
    let created = serde_json::to_value(created).unwrap();
    assert_eq!(created["openapi_spec_url"], hosted);
    assert_eq!(created["status"], "pending_auth");
    u.instance = created["id"].as_str().unwrap().to_owned();
    let connection_id = created["connection_id"].as_str().unwrap();
    let key_id = created["api_key_id"].as_str().unwrap();
    assert_ne!(u.instance, previous_service.id);
    assert_ne!(key_id, previous_key_id.as_str());
    assert_ne!(Some(connection_id), previous_key.connection_id.as_deref());
    assert!(Uuid::parse_str(connection_id).is_ok());
    let pending = credentials
        .find_one(doc! {"_id":key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.status, "pending_auth");
    assert_eq!(pending.user_id, u.f.owner);
    assert_eq!(pending.provider_config_id.as_ref(), Some(provider_id));
    assert_eq!(pending.connection_id.as_deref(), Some(connection_id));
    assert_eq!(pending.credential_source.as_deref(), Some("byo"));
    assert_eq!(pending.credential_type, "oauth2");
    assert!(pending.access_token_encrypted.is_none());
    assert!(pending.user_oauth_client_id_encrypted.is_some());
    assert!(pending.user_oauth_client_secret_encrypted.is_some());
    assert_eq!(
        credentials
            .count_documents(doc! {"user_id":&u.f.owner})
            .await
            .unwrap(),
        before_keys + 1
    );
    assert_eq!(
        credentials
            .count_documents(doc! {"connection_id":connection_id})
            .await
            .unwrap(),
        1
    );
    let new_service = db
        .collection::<crate::models::user_service::UserService>("user_services")
        .find_one(doc! {"_id":&u.instance})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new_service.api_key_id.as_deref(), Some(key_id));
    assert_eq!(new_service.auth_method, "bearer");
    assert_eq!(new_service.auth_key_name, "Authorization");
    // Complete the same connection-bound writer used by the OAuth callback.
    // Tokens and client values are synthetic and never leave the local mock.
    crate::services::user_api_key_service::write_oauth_tokens_to_key(
        db,
        &u.f.state.encryption_keys,
        connection_id,
        PROVISIONED_OAUTH_TOKEN,
        None,
        Some("contact:user.base:readonly offline_access bitable:app:readonly"),
        Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        None,
    )
    .await
    .unwrap();
    let authorized = credentials
        .find_one(doc! {"_id":key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(authorized.status, "active");
    assert_eq!(authorized.id, pending.id);
    assert_eq!(authorized.connection_id, pending.connection_id);
    assert!(authorized.access_token_encrypted.is_some());
    assert!(authorized.credential_epoch > pending.credential_epoch);
    let previous_after = db
        .collection::<bson::Document>("user_api_keys")
        .find_one(doc! {"_id":previous_key_id})
        .await
        .unwrap()
        .unwrap();
    assert!(
        previous_after == previous_raw,
        "new-connection authorization changed the previous credential"
    );

    let (agent, home) = crate::services::assistant_team_service::create_specialist(
        db,
        &u.f.state.encryption_keys,
        &u.f.owner,
        crate::services::assistant_team_service::CreateRequest {
            machines: None,
            logins: None,
            name: "onboarding-reader".into(),
            description: "Read disposable synthetic documents".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: crate::services::assistant_team_service::GrantTargets {
                service_ids: vec![u.instance.clone()],
                ..Default::default()
            },
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    flag(
        &u.f,
        crate::services::feature_flag_service::AGENT_OPERATION_SCOPES_FLAG_KEY,
        true,
    )
    .await;
    let request: crate::services::assistant_nyxagent::TurnRequest = serde_json::from_value(
        json!({"conversation_id":home.id,"text":"Read only the disposable fixture"}),
    )
    .unwrap();
    u.f.row = crate::services::assistant_nyxagent::begin_turn(
        db,
        &u.f.owner,
        &request,
        &u.f.state.encryption_keys,
    )
    .await
    .unwrap();
    assert_eq!(u.f.row.agent_id, Some(agent.id));
    u.f.chat = crate::services::assistant_acknowledgement_service::for_key(
        db,
        &u.f.owner,
        Some(&u.f.row.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    u
}

async fn author_reader_grant(u: &BaseFixture) {
    use axum::{
        Json,
        extract::{Path, State},
    };
    let agent = u.f.row.agent_id.as_ref().unwrap();
    let Json(options) = crate::handlers::assistant_team::agent_operations(
        State(u.f.state.clone()),
        crate::test_utils::test_auth_user(&u.f.owner),
        Path(agent.clone()),
    )
    .await
    .unwrap();
    let options = serde_json::to_value(options).unwrap();
    let service = options
        .as_array()
        .unwrap()
        .iter()
        .find(|service| service["service_id"] == u.instance)
        .unwrap();
    let operation = service["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["endpoint_id"] == u.endpoint.id)
        .unwrap();
    assert_eq!(operation["read_only"], true);
    let selection=serde_json::from_value(json!({
        "expected_revision":service["revision"],"all_operations":false,"endpoint_ids":[u.endpoint.id],"rules":[],
        "inputs":{u.endpoint.id.clone():{"path":{"table_id":{"type":"exact","value":"tbl2586"}}}}
    })).unwrap();
    let Json(updated) = crate::handlers::assistant_team::set_agent_operations(
        State(u.f.state.clone()),
        crate::test_utils::test_auth_user(&u.f.owner),
        Path((agent.clone(), u.instance.clone())),
        Json(selection),
    )
    .await
    .unwrap();
    assert_eq!(
        updated,
        json!({
            "agent_id": agent,
            "service_id": u.instance,
            "revision": service["revision"].as_i64().unwrap() + 1,
        })
    );
}

async fn assert_reader_search(u: &BaseFixture, auth: &McpAuthContext, visible: bool) {
    let name = "receipts__bitable_attachment_read";
    let search = rpc(
        &u.f,
        auth,
        "tools/call",
        Some(json!({"name":"nyx__search_tools","arguments":{"query":name}})),
    )
    .await;
    assert_eq!(search["result"]["isError"], false, "{search}");
    let result = payload(&search);
    let reader = result["matches"]
        .as_array()
        .unwrap_or_else(|| panic!("missing search tool list: {search}"))
        .iter()
        .find(|tool| tool["name"] == name);
    assert_eq!(reader.is_some(), visible, "{search}");
    if let Some(reader) = reader {
        assert_eq!(reader["service_id"], u.instance);
        assert_eq!(reader["executable"], true);
        assert_eq!(reader["chat_access"], "granted");
    }
}

#[tokio::test]
async fn normal_byo_oauth_inherited_spec_supports_grant_discovery_and_direct_read() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = provisioned_reader_fixture().await;
    mount_base_with_oauth(
        &u,
        &["fileFirst2586"],
        std::time::Duration::ZERO,
        PROVISIONED_OAUTH_TOKEN,
    )
    .await;
    let auth = authenticate(&u.f).await;
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    assert!(
        !list
            .to_string()
            .contains("receipts__bitable_attachment_read")
    );
    assert_reader_search(&u, &auth, false).await;
    author_reader_grant(&u).await;
    let auth = authenticate(&u.f).await;
    assert_reader_search(&u, &auth, true).await;
    let row = chat_authority_tests::signature_row(&u.f, "receipts__bitable_attachment_read").await;
    assert!(row["signature"].as_str().unwrap().ends_with(
        "Promise<{ chunk: number; file_name: string; has_more: boolean; mime_type: string; ocr_used: false; page: number; size: number; text: string; total_chunks: number; total_pages: number }>"), "{row}");
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    assert!(
        list.to_string()
            .contains("receipts__bitable_attachment_read"),
        "{list}"
    );
    let catalog = mcp_service::load_operation_catalog(
        &u.f.state.db,
        u.f.state.node_ws_manager.as_ref(),
        &auth.user_id,
        mcp_node_scope(&auth),
        mcp_service_scope(&auth),
    )
    .await
    .unwrap();
    let service = catalog
        .services
        .iter()
        .find(|service| service.service_id == u.instance)
        .unwrap();
    let reader = service
        .endpoints
        .iter()
        .find(|endpoint| endpoint.name == OP)
        .unwrap();
    assert_eq!(reader.endpoint_id, u.endpoint.id);
    assert_eq!(
        mcp_service::producer_operation_generation(service, reader),
        Some(u.endpoint.operation_generation)
    );
    for meta in [false, true] {
        let reply = named_call(&u, &auth, meta, OP, selectors()).await;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        assert_eq!(payload(&reply)["text"], FILE_TEXT);
    }
    cleanup(u).await;
}

#[tokio::test]
async fn inherited_reader_rejects_custom_other_hosted_mounts_withdrawal_and_wrong_oauth_principal()
{
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = provisioned_reader_fixture().await;
    author_reader_grant(&u).await;
    let auth = authenticate(&u.f).await;
    let db = &u.f.state.db;
    let service = db
        .collection::<bson::Document>("user_services")
        .find_one(doc! {"_id":&u.instance})
        .await
        .unwrap()
        .unwrap();
    let endpoint_id = service.get_str("endpoint_id").unwrap();
    let key_id = service.get_str("api_key_id").unwrap();
    let endpoints = db.collection::<bson::Document>("user_endpoints");
    for mount in [
        "https://custom.invalid/spec.json",
        "https://nyxid.test/api/v1/catalog-specs/lark-bot/openapi.json",
        "https://other.invalid/api/v1/catalog-specs/lark/openapi.json",
        "https://nyxid.test/api/v1/catalog-specs/lark/openapi.json?edited=true",
    ] {
        endpoints
            .update_one(
                doc! {"_id":endpoint_id},
                doc! {"$set":{"openapi_spec_url":mount}},
            )
            .await
            .unwrap();
        let list = rpc(&u.f, &auth, "tools/list", None).await;
        assert!(
            !list
                .to_string()
                .contains("receipts__bitable_attachment_read"),
            "{list}"
        );
        assert_reader_search(&u, &auth, false).await;
        for meta in [false, true] {
            assert_error(&named_call(&u, &auth, meta, OP, selectors()).await);
        }
        assert!(requests(&u).await.is_empty());
    }
    endpoints
        .update_one(
            doc! {"_id":endpoint_id},
            doc! {"$set":{"openapi_spec_url":u.catalog.openapi_spec_url.as_deref().unwrap()}},
        )
        .await
        .unwrap();
    let rows = db.collection::<bson::Document>(service_endpoint::COLLECTION_NAME);
    rows.update_one(
        doc! {"_id":&u.endpoint.id},
        doc! {"$set":{"publication":"paused"}},
    )
    .await
    .unwrap();
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    assert!(
        !list
            .to_string()
            .contains("receipts__bitable_attachment_read")
    );
    assert_reader_search(&u, &auth, false).await;
    assert_error(&named_call(&u, &auth, false, OP, selectors()).await);
    rows.update_one(
        doc! {"_id":&u.endpoint.id},
        doc! {"$set":{"publication":"published"}},
    )
    .await
    .unwrap();
    db.collection::<bson::Document>("user_api_keys")
        .update_one(
            doc! {"_id":key_id},
            doc! {"$set":{"provider_config_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    assert!(
        !list
            .to_string()
            .contains("receipts__bitable_attachment_read")
    );
    assert_reader_search(&u, &auth, false).await;
    assert_error(&named_call(&u, &auth, false, OP, selectors()).await);
    assert!(requests(&u).await.is_empty());
    cleanup(u).await;
}

fn download_path(token: &str) -> String {
    format!("/open-apis/drive/v1/medias/{token}/download")
}

async fn mount_base(u: &BaseFixture, tokens: &[&str], record_delay: std::time::Duration) {
    mount_base_with_oauth(u, tokens, record_delay, "owner-oauth-test-token").await;
}

async fn mount_base_with_oauth(
    u: &BaseFixture,
    tokens: &[&str],
    record_delay: std::time::Duration,
    access_token: &str,
) {
    use wiremock::matchers::query_param;
    let authorization = format!("Bearer {access_token}");
    let fields = json!({"code":0,"data":{"has_more":false,"items":[{"field_id":"fld2586","field_name":"Resume","type":17}]}});
    Mock::given(method("GET"))
        .and(path(FIELD_PATH))
        .and(header("authorization", authorization.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(fields))
        .mount(&u.server)
        .await;

    let extra = json!({"bitablePerm":{"tableId":"tbl2586"}}).to_string();
    let mut cells = Vec::new();
    for token in tokens {
        let path = download_path(token);
        let url =
            url::Url::parse_with_params(&format!("{}{path}", u.server.uri()), [("extra", &extra)])
                .unwrap();
        cells.push(json!({"name":PRIVATE_FILENAME,"file_token":token,"type":"text/plain","size":FILE_TEXT.len(),"url":url.as_str()}));
        Mock::given(method("GET"))
            .and(wiremock::matchers::path(path.as_str()))
            .and(query_param("extra", &extra))
            .and(header("authorization", authorization.as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(FILE_TEXT.as_bytes(), "text/plain"),
            )
            .mount(&u.server)
            .await;
    }
    let record =
        json!({"code":0,"data":{"record":{"record_id":"rec2586","fields":{"Resume":cells}}}});
    Mock::given(method("GET"))
        .and(path(RECORD_PATH))
        .and(header("authorization", authorization.as_str()))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(record_delay)
                .set_body_json(record),
        )
        .mount(&u.server)
        .await;
}

async fn mount_document(u: &BaseFixture, file: Value, bytes: &[u8], mime: &str) {
    Mock::given(method("GET"))
        .and(path(FIELD_PATH))
        .and(header("authorization", "Bearer owner-oauth-test-token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{
                "has_more":false,"items":[{"field_id":"fld2586","field_name":"Resume","type":17}]
            }})),
        )
        .mount(&u.server)
        .await;
    Mock::given(method("GET"))
        .and(path(RECORD_PATH))
        .and(header("authorization", "Bearer owner-oauth-test-token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{
                "record":{"record_id":"rec2586","fields":{"Resume":[file.clone()]}}
            }})),
        )
        .mount(&u.server)
        .await;
    Mock::given(method("GET"))
        .and(path(download_path(file["file_token"].as_str().unwrap())))
        .and(header("authorization", "Bearer owner-oauth-test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(bytes, mime))
        .mount(&u.server)
        .await;
}

fn text_file() -> Value {
    json!({"name":PRIVATE_FILENAME,"file_token":"fileBound2586","type":"text/plain","size":FILE_TEXT.len()})
}

#[tokio::test]
async fn program_reader_refusal_and_repaired_read() {
    use crate::handlers::mcp_transport::service_tool_outcome_tests::programs_tests::{
        caught_refusal, chat_key, enable, run,
    };
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    enable(&u.f).await;
    let key = chat_key(&u.f).await;
    mount_document(&u, text_file(), FILE_TEXT.as_bytes(), "text/plain").await;
    Mock::given(path(FIELD_PATH))
        .respond_with(ResponseTemplate::new(403))
        .with_priority(1)
        .up_to_n_times(2)
        .mount(&u.server)
        .await;
    let mut args = Box::pin(caught_refusal(
        &u.f,
        &key,
        "receipts__bitable_attachment_read",
        selectors(),
    ))
    .await;
    assert_eq!(requests(&u).await.len(), 2);
    args["run"] = json!("new");
    let result = Box::pin(run(&u.f, &key, args, false)).await;
    assert_eq!(result["value"]["text"], FILE_TEXT, "{result}");
    assert_eq!(result["changes"], 0);
    cleanup(u).await;
}

#[tokio::test]
async fn reader_discovery_hides_ungranted_operation_and_labels_granted_reader_read_only() {
    let u = reader_fixture().await;
    let auth = authenticate(&u.f).await;
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    assert!(list["result"]["tools"].is_array(), "{list}");
    assert!(
        !list
            .to_string()
            .contains("receipts__bitable_attachment_read")
    );
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    let reader = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "receipts__bitable_attachment_read")
        .unwrap_or_else(|| panic!("reader missing from discovery: {list}"));
    assert_eq!(reader["annotations"]["readOnlyHint"], true);
    assert_eq!(reader["annotations"]["destructiveHint"], false);
    assert!(
        reader["description"]
            .as_str()
            .unwrap()
            .contains("does not modify records or files")
    );
    for index in ["page", "chunk"] {
        let mut args = selectors();
        args[index] = json!(0);
        let reply = named_call(&u, &auth, false, OP, args).await;
        assert_error(&reply);
        assert!(text(&reply).contains("INVALID_ARGUMENTS"), "{reply}");
    }
    assert!(requests(&u).await.is_empty());
    cleanup(u).await;
}

#[tokio::test]
async fn reader_checks_permission_table_and_cell_before_media_and_accepts_ordinary_reads() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    for (context, accepted) in [
        (None, true),
        (Some(json!({"tableId":"tbl2586","rev":32})), true),
        (
            Some(
                json!({"tableId":"tbl2586","attachments":{"fld2586":{"rec2586":["fileBound2586"]}}}),
            ),
            true,
        ),
        (Some(json!({"tableId":"tblOther","rev":32})), false),
        (
            Some(
                json!({"tableId":"tbl2586","attachments":{"fldOther":{"rec2586":["fileBound2586"]}}}),
            ),
            false,
        ),
        (
            Some(
                json!({"tableId":"tbl2586","attachments":{"fld2586":{"recOther":["fileBound2586"]}}}),
            ),
            false,
        ),
        (
            Some(json!({"tableId":"tbl2586","attachments":{"fld2586":{"rec2586":["fileOther"]}}})),
            false,
        ),
    ] {
        u.server.reset().await;
        let mut file = text_file();
        let extra = context.map(|context| json!({"bitablePerm":context}));
        if let Some(extra) = &extra {
            file["extra"] = extra.clone();
        }
        mount_document(&u, file, FILE_TEXT.as_bytes(), "text/plain").await;
        let reply = named_call(&u, &auth, false, OP, selectors()).await;
        let requests = requests(&u).await;
        let media: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path().contains("/medias/"))
            .collect();
        if accepted {
            assert_eq!(reply["result"]["isError"], false, "{reply}");
            assert_eq!(payload(&reply)["text"], FILE_TEXT);
            assert_eq!(media.len(), 1);
            let actual = media[0]
                .url
                .query_pairs()
                .find(|(key, _)| key == "extra")
                .map(|(_, value)| serde_json::from_str::<Value>(&value).unwrap());
            assert_eq!(actual, extra);
        } else {
            assert_error(&reply);
            assert!(text(&reply).contains("LARK_INVALID_RESPONSE"), "{reply}");
            assert!(media.is_empty());
        }
    }
    cleanup(u).await;
}

#[tokio::test]
async fn reader_detects_field_rename_reassignment_and_type_change_before_media() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    for (after, expected) in [
        (
            json!([{"field_id":"fld2586","field_name":"Renamed","type":17},
            {"field_id":"fldOther","field_name":"Resume","type":17}]),
            "FIELD_CHANGED",
        ),
        (
            json!([{"field_id":"fldOther","field_name":"Resume","type":17}]),
            "FIELD_NOT_FOUND",
        ),
        (
            json!([{"field_id":"fld2586","field_name":"Resume","type":1}]),
            "FIELD_NOT_ATTACHMENT",
        ),
    ] {
        u.server.reset().await;
        mount_document(&u, text_file(), FILE_TEXT.as_bytes(), "text/plain").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        Mock::given(path(FIELD_PATH))
            .respond_with(move |_request: &wiremock::Request| {
                let items = if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!([{"field_id":"fld2586","field_name":"Resume","type":17}])
                } else {
                    after.clone()
                };
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code":0,"data":{"has_more":false,"items":items}}))
            })
            .with_priority(1)
            .mount(&u.server)
            .await;
        let reply = named_call(&u, &auth, false, OP, selectors()).await;
        assert_error(&reply);
        assert!(text(&reply).contains(expected), "{reply}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(
            requests(&u)
                .await
                .iter()
                .all(|r| !r.url.path().contains("/medias/"))
        );
    }
    cleanup(u).await;
}

#[tokio::test]
async fn reader_classifies_uncoded_metadata_404_by_the_child_resource() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    for (request_path, expected) in [
        (FIELD_PATH, "TABLE_NOT_FOUND"),
        (RECORD_PATH, "RECORD_NOT_FOUND"),
    ] {
        for non_json in [true, false] {
            u.server.reset().await;
            mount_document(&u, text_file(), FILE_TEXT.as_bytes(), "text/plain").await;
            let response = if non_json {
                ResponseTemplate::new(404).set_body_string("private gateway detail")
            } else {
                ResponseTemplate::new(404).set_body_json(json!({"msg":"private provider detail"}))
            };
            Mock::given(path(request_path))
                .respond_with(response)
                .with_priority(1)
                .mount(&u.server)
                .await;
            let reply = named_call(&u, &auth, false, OP, selectors()).await;
            assert_error(&reply);
            assert!(text(&reply).contains(expected), "{reply}");
            assert!(!text(&reply).contains("private"));
            assert!(
                requests(&u)
                    .await
                    .iter()
                    .all(|r| !r.url.path().contains("/medias/"))
            );
        }
    }
    cleanup(u).await;
}

#[tokio::test]
async fn reader_classifies_non_json_metadata_429_and_provider_rate_limit_code() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    for request_path in [FIELD_PATH, RECORD_PATH] {
        for non_json in [true, false] {
            u.server.reset().await;
            mount_document(&u, text_file(), FILE_TEXT.as_bytes(), "text/plain").await;
            let response = if non_json {
                ResponseTemplate::new(429).set_body_string("private gateway rate-limit detail")
            } else {
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code":1254290,"msg":"private provider detail"}))
            };
            Mock::given(path(request_path))
                .respond_with(response)
                .with_priority(1)
                .mount(&u.server)
                .await;
            let reply = named_call(&u, &auth, false, OP, selectors()).await;
            assert_error(&reply);
            assert!(text(&reply).contains("LARK_RATE_LIMITED"), "{reply}");
            assert!(!text(&reply).contains("private"));
            assert!(
                requests(&u)
                    .await
                    .iter()
                    .all(|r| !r.url.path().contains("/medias/"))
            );
        }
    }
    cleanup(u).await;
}

#[tokio::test]
async fn reader_mcp_to_mock_three_page_pdf_preserves_order_without_a_file_token() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    let paragraphs = [
        "Synthetic project overview",
        "Responsibilities in Rust",
        "Ordered final experience",
    ];
    let bytes = crate::services::attachment_extraction::pdf_fixture(&paragraphs.map(Some), 0);
    let file = json!({"name":"synthetic-experience.pdf","file_token":"filePdf2586","type":"application/pdf","size":bytes.len()});
    mount_document(&u, file, &bytes, "application/pdf").await;
    let mut actual = Vec::new();
    for (index, expected) in paragraphs.iter().enumerate() {
        let mut args = selectors();
        if index > 0 {
            args["page"] = json!(index + 1);
        }
        let started = std::time::Instant::now();
        let reply = named_call(&u, &auth, index == 1, OP, args).await;
        let elapsed = started.elapsed();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        assert!(
            elapsed < std::time::Duration::from_secs(30),
            "MCP-to-mock page read took {elapsed:?}"
        );
        eprintln!("synthetic 3-page PDF, MCP page {}: {elapsed:?}", index + 1);
        let value = payload(&reply);
        let text = value["text"].as_str().unwrap().trim();
        assert_eq!(text, *expected);
        actual.push(text.to_owned());
        assert_eq!(value["page"], index + 1);
        assert_eq!(value["total_pages"], 3);
        assert_eq!(value["total_chunks"], 1);
        assert_eq!(value["has_more"], index < 2);
        assert_eq!(value["ocr_used"], false);
    }
    assert_eq!(actual, paragraphs);
    assert_eq!(
        requests(&u)
            .await
            .iter()
            .filter(|r| r.url.path().contains("/medias/"))
            .count(),
        3
    );
    cleanup(u).await;
}

#[tokio::test]
async fn record_reader_exact_grant_two_files_advanced_permissions_and_private_activity() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    mount_base(
        &u,
        &["fileFirst2586", "fileSecond2586"],
        std::time::Duration::ZERO,
    )
    .await;
    let auth = authenticate(&u.f).await;
    assert_error(&named_call(&u, &auth, false, OP, selectors()).await);
    assert!(requests(&u).await.is_empty());
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    let mut outside = selectors();
    outside["table_id"] = json!("tblElsewhere");
    assert_error(&named_call(&u, &auth, true, OP, outside).await);
    assert!(requests(&u).await.is_empty());
    for token in [None, Some("fileNotInRecord")] {
        let mut args = selectors();
        if let Some(token) = token {
            args["file_token"] = json!(token);
        }
        assert_error(&named_call(&u, &auth, false, OP, args).await);
        assert!(
            requests(&u)
                .await
                .iter()
                .all(|r| !r.url.path().contains("/medias/"))
        );
    }
    let attachments =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME);
    let before = attachments.count_documents(doc! {}).await.unwrap();
    for (meta, token) in [(false, "fileFirst2586"), (true, "fileSecond2586")] {
        let mut args = selectors();
        args["file_token"] = json!(token);
        let context =
            crate::turn_trace::TurnContext::for_turn(u.f.chat.turn_id.as_deref().unwrap()).unwrap();
        let (reply, trace) = crate::turn_trace::capture(crate::turn_trace::scope(
            Some(context),
            named_call(&u, &auth, meta, OP, args),
        ))
        .await;
        assert!(!trace.is_empty());
        let trace = serde_json::to_string(&trace).unwrap();
        for marker in [
            FILE_TEXT,
            PRIVATE_FILENAME,
            token,
            "owner-oauth-test-token",
            "bitablePerm",
        ] {
            assert!(!trace.contains(marker), "private data in turn trace");
        }
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        let value = payload(&reply);
        assert_eq!(value["text"], FILE_TEXT);
        assert_eq!(value["file_name"], PRIVATE_FILENAME);
        assert_eq!(value["ocr_used"], false);
        assert_eq!(value["total_pages"], 1);
        assert_eq!(value["has_more"], false);
        assert!(
            requests(&u)
                .await
                .iter()
                .any(|r| r.url.path() == download_path(token))
        );
    }
    assert_eq!(attachments.count_documents(doc! {}).await.unwrap(), before);
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>("assistant_tool_results")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    // The normal activity feed lives on the conversation and settled message.
    let audit =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while audit
            .count_documents(doc! {"event_type":"mcp_tool_call"})
            .await
            .unwrap()
            < 2
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    for collection in [
        crate::models::audit_log::COLLECTION_NAME,
        crate::models::assistant_conversation::COLLECTION_NAME,
        crate::models::assistant_message::COLLECTION_NAME,
        crate::models::assistant_acknowledgement::COLLECTION_NAME,
        crate::services::assistant_service_execution::COLLECTION,
    ] {
        let rows: Vec<_> =
            u.f.state
                .db
                .collection::<bson::Document>(collection)
                .find(doc! {})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
        for row in rows {
            let row = row.to_string();
            for secret in [
                FILE_TEXT,
                PRIVATE_FILENAME,
                "fileFirst2586",
                "fileSecond2586",
                "owner-oauth-test-token",
                "bitablePerm",
            ] {
                assert!(!row.contains(secret), "private data in {collection}");
            }
        }
    }
    cleanup(u).await;
}

#[tokio::test]
async fn record_reader_grant_revoked_during_record_read_stops_before_media_request() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    mount_base(&u, &["fileFirst2586"], std::time::Duration::from_secs(2)).await;
    let auth = authenticate(&u.f).await;
    let call = named_call(&u, &auth, false, OP, selectors());
    let revoke = async {
        wait_path(&u, RECORD_PATH).await;
        u.f.state
            .db
            .collection::<bson::Document>("api_keys")
            .update_one(
                doc! {"_id":&u.f.chat.api_key_id},
                doc! {"$unset":{"assistant_operation_scopes":""}},
            )
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(call, revoke);
    assert_error(&result);
    assert!(
        requests(&u)
            .await
            .iter()
            .all(|r| !r.url.path().contains("/medias/"))
    );
    cleanup(u).await;
}

#[tokio::test]
async fn record_reader_oauth_rotation_during_record_read_stops_before_media_request() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    for swap_key_id in [false, true] {
        let u = reader_fixture().await;
        grant_reader(&u).await;
        mount_base(
            &u,
            &["fileRotationRefused"],
            std::time::Duration::from_secs(2),
        )
        .await;
        let auth = authenticate(&u.f).await;
        let services = u.f.state.db.collection::<bson::Document>("user_services");
        let credentials = u.f.state.db.collection::<bson::Document>("user_api_keys");
        let connection = services
            .find_one(doc! {"_id": &u.instance})
            .await
            .unwrap()
            .unwrap();
        let credential_id = connection.get_str("api_key_id").unwrap();
        let current = credentials
            .find_one(doc! {"_id":credential_id})
            .await
            .unwrap()
            .unwrap();
        let epoch = current.get_i64("credential_epoch").unwrap_or(1);
        let replacement =
            if swap_key_id {
                let id = Uuid::new_v4().to_string();
                KeySecret::AccessToken.insert(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                doc! {
                    "_id": &id, "user_id": &u.f.owner, "label": "Replacement OAuth fixture",
                    "credential_type": "oauth2", "status": "active",
                    "provider_config_id": current.get_str("provider_config_id").unwrap(),
                    "credential_epoch": epoch,
                    "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
                },
                b"owner-oauth-test-token",
            ).await;
                Some(id)
            } else {
                None
            };
        let call = named_call(&u, &auth, false, OP, selectors());
        let rotate = async {
            wait_path(&u, RECORD_PATH).await;
            if let Some(id) = replacement {
                let update = services
                    .update_one(
                        doc! {"_id": &u.instance, "api_key_id": credential_id},
                        doc! {"$set": {"api_key_id":id}},
                    )
                    .await
                    .unwrap();
                assert_eq!(update.modified_count, 1);
            } else {
                bump_credential_epoch(&u.f, credential_id, epoch).await;
            }
        };
        let (result, ()) = tokio::join!(call, rotate);
        assert_error(&result);
        assert!(
            requests(&u)
                .await
                .iter()
                .all(|r| !r.url.path().contains("/medias/"))
        );
        cleanup(u).await;
    }
}

#[tokio::test]
async fn record_reader_refuses_platform_binding_with_a_retained_oauth_key() {
    let u = reader_fixture().await;
    grant_reader(&u).await;
    mount_base(&u, &["filePlatformRefused"], std::time::Duration::ZERO).await;
    u.f.state
        .db
        .collection::<bson::Document>("user_services")
        .update_one(
            doc! {"_id": &u.instance, "api_key_id": {"$type": "string"}},
            doc! {"$set": {"credential_binding": "platform"}},
        )
        .await
        .map(|outcome| assert_eq!(outcome.modified_count, 1))
        .unwrap();
    let auth = authenticate(&u.f).await;
    assert_error(&named_call(&u, &auth, false, OP, selectors()).await);
    assert!(requests(&u).await.is_empty());
    cleanup(u).await;
}

#[tokio::test]
async fn scheduled_specialist_reads_two_attachments_under_one_run_budget() {
    use crate::models::{
        agent_operation_scope::OperationSelection,
        trigger::{TriggerDelivery, TriggerVerification},
        trigger_run::{self, RunOutcome, TriggerRun},
        trigger_schedule::{
            DeliverTo, IntervalUnit, OverlapPolicy, ScheduleKind, ScheduleSpec, ThreadPolicy,
            TriggerSource,
        },
    };
    use crate::services::{
        agent_operation_scope_service as scopes, assistant_nyxagent as engine,
        assistant_team_service as team, trigger_schedule as schedules, trigger_service,
    };
    use axum::{
        Json, Router,
        extract::State,
        response::{Sse, sse::Event},
        routing::post,
    };
    use std::{convert::Infallible, sync::Arc};
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = Arc::new(reader_fixture().await);
    mount_base(
        &u,
        &["fileScheduledA", "fileScheduledB"],
        std::time::Duration::ZERO,
    )
    .await;
    let db = &u.f.state.db;
    let owner = &u.f.owner;
    let (agent, _) = team::create_specialist(
        db,
        &u.f.state.encryption_keys,
        owner,
        team::CreateRequest {
            machines: None,
            logins: None,
            name: "schedule-reader".into(),
            description: "Read synthetic Base attachments".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: team::GrantTargets {
                service_ids: vec![u.instance.clone()],
                ..Default::default()
            },
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    flag(
        &u.f,
        crate::services::feature_flag_service::AGENT_OPERATION_SCOPES_FLAG_KEY,
        true,
    )
    .await;
    let selection = OperationSelection {
        expected_revision: 0,
        all_operations: false,
        endpoint_ids: vec![u.endpoint.id.clone()],
        rules: Vec::new(),
        contract_digest: None,
        inputs: Default::default(),
    };
    scopes::set(db, owner, &agent.id, &u.instance, &selection, true)
        .await
        .unwrap();
    schedules::indexes(db).await.unwrap();

    async fn model_callback(
        State(u): State<Arc<BaseFixture>>,
        headers: axum::http::HeaderMap,
        Json(request): Json<Value>,
    ) -> Sse<impl futures::Stream<Item = Result<Event, Infallible>>> {
        let mut key_header = axum::http::HeaderMap::new();
        let bearer = headers["authorization"].to_str().unwrap();
        key_header.insert(
            "x-api-key",
            bearer.strip_prefix("Bearer ").unwrap().parse().unwrap(),
        );
        let auth = authenticate_mcp(&u.f.state, &key_header, false)
            .await
            .unwrap();
        let chat = auth.chat.as_ref().unwrap();
        assert!(chat.turn_live && !chat.guest);
        assert_eq!(auth.allowed_service_ids, vec![u.instance.clone()]);
        assert!(!auth.allow_all_services);
        assert!(
            auth.assistant_operation_scopes[&u.instance]
                .operations
                .iter()
                .any(|op| op.endpoint_id.as_deref() == Some(&u.endpoint.id))
        );
        for (via_meta, token) in [(false, "fileScheduledA"), (true, "fileScheduledB")] {
            let mut args = selectors();
            args["file_token"] = json!(token);
            let value = Box::pin(named_call(&u, &auth, via_meta, OP, args)).await;
            assert_eq!(value["result"]["isError"], false, "{value}");
            assert_eq!(payload(&value)["text"], FILE_TEXT);
        }
        let session = format!("conv_{}", Uuid::new_v4().simple());
        let response = format!("resp_{}_{}", &session[5..], Uuid::new_v4().simple());
        let mut events = Vec::new();
        if request["background"] == true {
            let created = json!({"type":"response.created","sequence_number":0,
                "response":{"id":response,"conversation":{"id":session}}});
            events.push(Ok(Event::default().data(created.to_string())));
        }
        let result = json!({"type":"response.completed","sequence_number":1,
            "response":{"id":response,"conversation":{"id":session},
                "status":"completed","output":[{"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"Two synthetic attachments read."}]}]}});
        events.push(Ok(Event::default().data(result.to_string())));
        Sse::new(futures::stream::iter(events))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let fake = Router::new()
        .route("/v1/responses", post(model_callback))
        .with_state(Arc::clone(&u));
    let task = tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let mut model = downstream_service::test_helpers::dummy_service();
    model.slug = engine::SERVICE_SLUG.into();
    model.base_url = format!("http://{address}");
    model.service_category = "internal".into();
    model.auth_method = "none".into();
    model.requires_user_credential = false;
    model.forward_access_token = true;
    model.inject_delegation_token = false;
    model.credential_encrypted.clear();
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(model)
        .await
        .unwrap();
    let trigger = trigger_service::create(
        db,
        &u.f.state.encryption_keys,
        trigger_service::CreateInput {
            source: TriggerSource::Schedule,
            setup_watch_id: None,
            user_id: owner.clone(),
            label: "Synthetic document screening".into(),
            user_service_id: None,
            overlap: OverlapPolicy::Skip,
            schedule: Some(ScheduleSpec {
                timing: ScheduleKind::Every {
                    amount: 5,
                    unit: IntervalUnit::Minutes,
                    anchor: chrono::Utc::now(),
                },
                start: None,
                end: None,
                max_runs: None,
                grace_seconds: Some(60),
            }),
            verification: TriggerVerification::Schedule,
            delivery: TriggerDelivery::Assistant {
                confirmation_policy: Default::default(),
                agent_id: agent.id,
                thread_policy: Some(ThreadPolicy::Home),
                instruction: "Read two synthetic documents.".into(),
                deliver_to: DeliverTo::Thread,
            },
        },
    )
    .await
    .unwrap()
    .trigger;
    let queued = schedules::enqueue_now(db, &trigger).await.unwrap();
    Box::pin(crate::handlers::trigger_scheduler::tick(&u.f.state))
        .await
        .unwrap();
    let run = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let run = db
                .collection::<TriggerRun>(trigger_run::COLLECTION_NAME)
                .find_one(doc! {"_id": &queued.id})
                .await
                .unwrap()
                .unwrap();
            if matches!(
                run.outcome,
                RunOutcome::Completed | RunOutcome::Failed | RunOutcome::Skipped
            ) {
                break run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert_eq!(run.outcome, RunOutcome::Completed, "{:?}", run.reason);
    let thread = run.thread_id.as_deref().unwrap();
    assert_eq!(
        db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
            .count_documents(doc! {"conversation_id":thread,"kind":"action","status":"pending"})
            .await
            .unwrap(),
        0
    );
    let budget = db
        .collection::<bson::Document>(schedules::BUDGETS)
        .find_one(doc! {"_id":owner})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(budget.get_i32("hourly"), Ok(1));
    assert_eq!(budget.get_i32("daily"), Ok(1));
    assert_eq!(
        requests(&u)
            .await
            .iter()
            .filter(|request| request.url.path().contains("/medias/"))
            .count(),
        2
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn record_reader_denied_provider_and_wrong_field_or_record_never_fetch_media() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    for (field_type, record_id, status, expected) in [
        (17, "rec2586", 403, "LARK_FORBIDDEN"),
        (1, "rec2586", 200, "FIELD_NOT_ATTACHMENT"),
        (17, "recDifferent", 200, "LARK_INVALID_RESPONSE"),
    ] {
        u.server.reset().await;
        Mock::given(path(FIELD_PATH)).respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"code":0,"data":{"items":[{"field_name":"Resume","type":field_type,"field_id":"fld2586"}],"has_more":false}})
        )).mount(&u.server).await;
        Mock::given(path(RECORD_PATH)).respond_with(ResponseTemplate::new(status).set_body_json(
            json!({"code":0,"msg":"private provider message","data":{"record":{"record_id":record_id,"fields":{}}}})
        )).mount(&u.server).await;
        let reply = named_call(&u, &auth, false, OP, selectors()).await;
        assert_error(&reply);
        assert!(text(&reply).contains(expected), "{reply}");
        assert!(!text(&reply).contains("private provider message"));
        assert!(
            requests(&u)
                .await
                .iter()
                .all(|r| !r.url.path().contains("/medias/"))
        );
    }
    cleanup(u).await;
}

#[tokio::test]
async fn record_reader_cancellation_and_timeout_release_budget_without_retaining_content() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = reader_fixture().await;
    grant_reader(&u).await;
    let auth = authenticate(&u.f).await;
    let available = uploads::byte_budget::available_for_tests();
    let attachments =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME);
    let before = attachments.count_documents(doc! {}).await.unwrap();
    mount_base(&u, &["fileFirst2586"], std::time::Duration::from_secs(45)).await;
    {
        let call = named_call(&u, &auth, false, OP, selectors());
        tokio::select! {
            result = call => panic!("unexpected completion before cancellation: {result}"),
            () = wait_path(&u, RECORD_PATH) => {}
        }
    }
    assert_eq!(uploads::byte_budget::available_for_tests(), available);
    let reply = {
        // Only advance once the second request is on the wire. The cancelled
        // request above is still in the mock's request history.
        let call = named_call(&u, &auth, true, OP, selectors());
        tokio::pin!(call);
        tokio::select! {
            result = &mut call => panic!("unexpected completion before record read: {result}"),
            _ = tokio::time::sleep(std::time::Duration::from_secs(20)) => panic!("second record read did not start"),
            () = async {
                while requests(&u).await.iter().filter(|r| r.url.path() == RECORD_PATH).count() < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            } => {}
        }
        crate::test_utils::with_manual_clock(tokio::time::advance(
            crate::services::lark_base_attachment_read::DEADLINE,
        ))
        .await;
        call.await
    };
    assert_error(&reply);
    assert!(text(&reply).contains("TIMEOUT"), "{reply}");
    assert_eq!(uploads::byte_budget::available_for_tests(), available);
    assert!(
        requests(&u)
            .await
            .iter()
            .all(|r| !r.url.path().contains("/medias/"))
    );
    assert_eq!(attachments.count_documents(doc! {}).await.unwrap(), before);
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_tool_result::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    cleanup(u).await;
}

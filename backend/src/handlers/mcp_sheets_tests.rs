use super::*;
use crate::models::{downstream_service, user_endpoint, user_service};
use crate::services::billing::route_inventory::{
    BillingIngress, BillingRoutePolicy, enforce_billing_egress_classification,
};
use crate::test_utils::{
    connect_transaction_test_database, set_test_approval_preference, test_app_state, test_user,
    test_user_endpoint, test_user_service,
};
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

const TOOL: &str = "api-google-sheets__sheets_get_spreadsheet";

async fn sheets_fixture() -> (AppState, McpAuthContext, MockServer) {
    let server = MockServer::start().await;
    let db = connect_transaction_test_database("mcp_sheets").await;
    let actor = uuid::Uuid::new_v4().to_string();
    let mut catalog = downstream_service::test_helpers::dummy_service();
    catalog.id = uuid::Uuid::new_v4().to_string();
    catalog.slug = "api-google-sheets".into();
    catalog.created_by = "system".into();
    catalog.base_url = server.uri();
    catalog.proxy_operation_policy = Some(
        crate::services::google_workspace::GoogleProduct::Sheets
            .operation_policy()
            .unwrap(),
    );
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let state = test_app_state(db.clone());
    crate::test_utils::init_test_audit_chain_hmac_key();
    crate::services::catalog_spec_sync::sync_seeded_service_endpoints(&db)
        .await
        .unwrap();
    db.collection::<User>(USERS)
        .insert_one(test_user(&actor, crate::models::user::UserType::Person))
        .await
        .unwrap();
    let endpoint = test_user_endpoint(
        &uuid::Uuid::new_v4().to_string(),
        &actor,
        "Sheets",
        &server.uri(),
        None,
        Some(&catalog.id),
    );
    db.collection::<user_endpoint::UserEndpoint>(user_endpoint::COLLECTION_NAME)
        .insert_one(&endpoint)
        .await
        .unwrap();
    db.collection::<user_service::UserService>(user_service::COLLECTION_NAME)
        .insert_one(test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            &actor,
            &catalog.slug,
            &endpoint.id,
            Some(&catalog.id),
            None,
        ))
        .await
        .unwrap();
    set_test_approval_preference(&db, &actor, false).await;
    let mut auth = McpAuthContext::user(actor, AuthMethod::AccessToken);
    auth.scope = "proxy mcp".into();
    (state, auth, server)
}

async fn sheets_call(
    state: &AppState,
    auth: &McpAuthContext,
    args: Value,
    universal: bool,
) -> Response {
    let params = if universal {
        json!({"name":"nyx__call_tool","arguments":{"tool_name":TOOL,"arguments_json":args.to_string()}})
    } else {
        json!({"name":TOOL,"arguments":args})
    };
    let request = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params: Some(params),
    };
    let permit = enforce_billing_egress_classification(
        Some(BillingRoutePolicy::Metered(BillingIngress::Mcp)),
        BillingIngress::Mcp,
    )
    .unwrap();
    Box::pin(handle_tools_call(
        state, auth, None, &request, false, permit,
    ))
    .await
}

#[tokio::test]
async fn sheets_get_spreadsheet_sends_google_query_parameters() {
    let (state, auth, server) = sheets_fixture().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let cases = [
        (json!({}), ""),
        (
            json!({"ranges":"预订单"}),
            "?ranges=%E9%A2%84%E8%AE%A2%E5%8D%95",
        ),
        (
            json!({"ranges":"'预订单'"}),
            "?ranges=%27%E9%A2%84%E8%AE%A2%E5%8D%95%27",
        ),
        (
            json!({"ranges":"预订单!A1:B2"}),
            "?ranges=%E9%A2%84%E8%AE%A2%E5%8D%95%21A1%3AB2",
        ),
        (
            json!({"ranges":"'预订单'!A1:B2"}),
            "?ranges=%27%E9%A2%84%E8%AE%A2%E5%8D%95%27%21A1%3AB2",
        ),
        (
            json!({"fields":"spreadsheetId,sheets(properties/title)"}),
            "?fields=spreadsheetId%2Csheets%28properties%2Ftitle%29",
        ),
        (json!({"includeGridData":true}), "?includeGridData=true"),
        (json!({"includeGridData":false}), "?includeGridData=false"),
        (
            json!({"ranges":["预订单!A1:B2","'试用价目表'!D5"]}),
            "?ranges=%E9%A2%84%E8%AE%A2%E5%8D%95%21A1%3AB2&ranges=%27%E8%AF%95%E7%94%A8%E4%BB%B7%E7%9B%AE%E8%A1%A8%27%21D5",
        ),
    ];
    let mut expected = Vec::new();
    for (mut args, query) in cases {
        args["spreadsheetId"] = json!("example");
        let response = sheets_call(&state, &auth, args, false).await;
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        expected.push(format!("{}/v4/spreadsheets/example{query}", server.uri()));
    }
    let captured: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| {
            let host = request.headers.get("host").unwrap().to_str().unwrap();
            format!("http://{host}{}", &request.url[url::Position::BeforePath..])
        })
        .collect();
    eprintln!("{}", captured.join("\n"));
    assert_eq!(captured, expected);
    for (name, value) in [
        ("ranges", json!([{"cell":"private-data"}])),
        ("includeGridData", json!("private-data")),
        ("fields", json!(["private-data"])),
    ] {
        let mut args = json!({"spreadsheetId":"example"});
        args[name] = value;
        let response = sheets_call(&state, &auth, args, false).await;
        assert!(!tool_succeeded(&response));
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(
            text.contains(name) && !text.contains("private-data"),
            "{text}"
        );
    }
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        expected.len()
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn sheets_bad_request_returns_only_safe_provider_detail_on_both_mcp_paths() {
    let (state, auth, server) = sheets_fixture().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(400).set_body_json(json!({
        "error":{"code":400,"status":"INVALID_ARGUMENT","message":"Unable to parse range: private sheet data","details":[{"credential":"private token"}]}
    }))).mount(&server).await;
    for universal in [false, true] {
        let response =
            sheets_call(&state, &auth, json!({"spreadsheetId":"example"}), universal).await;
        use crate::models::assistant_conversation::{ActivityFailure, ToolFailure};
        let stored = bson::to_document(&activity_failure(&response).unwrap()).unwrap();
        let legacy: ToolFailure = bson::from_document(stored.clone()).unwrap();
        assert_eq!(legacy.kind, "service_status");
        assert_eq!(legacy.status, Some(400));
        let old_record = bson::to_document(&legacy).unwrap();
        let upgraded: ActivityFailure = bson::from_document(old_record).unwrap();
        assert!(upgraded.provider_detail.is_none());
        let reloaded: ActivityFailure = bson::from_document(stored).unwrap();
        let failure = serde_json::to_value(reloaded).unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(!reply.to_string().contains("private"), "{reply}");
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("INVALID_ARGUMENT") && text.contains("Unable to parse range"),
            "{text}"
        );
        assert_eq!(failure["kind"], "service_status");
        assert_eq!(failure["status"], 400);
        assert_eq!(
            failure["provider_detail"],
            "INVALID_ARGUMENT · Unable to parse range."
        );
    }
    state.db.drop().await.unwrap();
}

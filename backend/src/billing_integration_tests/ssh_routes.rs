use super::*;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn ssh_route_errors_reach_http_mcp_terminal_and_tunnel() {
    let db = connect_test_database("ssh_route_feedback").await.unwrap();
    let owner = insert_owner(&db).await;
    set_billing_fixture_approval_required(&db, &owner, false).await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let state = test_app_state_with_config(db.clone(), test_app_config());
    let token = route_access_token(&state, &owner);
    let (_, private) = crate::routes::build_router();
    let (address, server) = start_mounted_route_server(private.with_state(state.clone())).await;
    let (service, binding) = insert_ssh_route_service(
        &state,
        &owner,
        "ssh-feedback",
        "ssh.invalid",
        22,
        SshAuthMode::Cert,
        None,
    )
    .await;
    let path = format!("/api/v1/ssh/{}", service.id);
    let client = reqwest::Client::new();
    let args = json!({"command":"pwd","principal":"route","timeout_secs":1});
    let exec = || {
        client
            .post(format!("http://{address}{path}/exec"))
            .bearer_auth(&token)
            .json(&args)
            .send()
    };
    let response = exec().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let unbound = response.json::<Value>().await.unwrap();
    assert_eq!(unbound["error_code"], 1000);
    assert!(
        unbound["message"]
            .as_str()
            .unwrap()
            .contains("No node agent is bound")
    );

    // Online in storage but without a socket or a live owner lease.
    let node = insert_route_node(&state, &owner, "build host").await;
    db.collection::<UserService>(USER_SERVICES)
        .update_one(
            doc! {"_id": &binding.id},
            doc! {"$set":{"node_id": &node.id}},
        )
        .await
        .unwrap();
    let response = exec().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let error = response.json::<Value>().await.unwrap();
    assert_eq!(error["error_code"], 8001);
    assert_eq!(error["error"], "node_offline");
    let expected = r#"Node offline: Start node "build host" and try again."#;
    assert_eq!(error["message"], expected);

    let mcp = || {
        client
            .post(format!("http://{address}/mcp"))
            .bearer_auth(&token)
    };
    let init = mcp()
        .json(&json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26", "capabilities": {},
                "clientInfo": {"name": "ssh-test", "version": "1"}
            }
        }))
        .send()
        .await
        .unwrap();
    let mut arguments = args.clone();
    arguments["service"] = json!(binding.slug);
    let result = mcp()
        .header("mcp-session-id", &init.headers()["mcp-session-id"])
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "nyx__ssh_exec", "arguments": arguments}
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["result"]["isError"], true);
    assert_eq!(
        result["result"]["content"][0]["text"],
        format!("SSH exec failed: {expected}")
    );

    for suffix in ["", "/terminal?principal=route"] {
        let mut request = format!("ws://{address}{path}{suffix}")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(10), socket.next())
                .await
                .expect("SSH route feedback")
                .unwrap()
                .unwrap();
            match frame {
                Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.unwrap(),
                Message::Text(text) if !suffix.is_empty() => {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(frame["type"], "error");
                    assert_eq!(frame["message"], expected);
                    break;
                }
                Message::Close(Some(close)) if suffix.is_empty() => {
                    assert_eq!(u16::from(close.code), 1011);
                    assert_eq!(close.reason.as_str(), expected);
                    break;
                }
                _ => panic!("unexpected SSH frame"),
            }
        }
    }

    // A malformed binding fails the typed database read, even with an offline pin.
    db.collection::<bson::Document>(crate::models::node_service_binding::COLLECTION_NAME)
        .insert_one(doc! {"service_id":&service.id,"user_id":&owner,"is_active":true,"node_id":42})
        .await
        .unwrap();
    let response = exec().await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let error = response.json::<Value>().await.unwrap();
    assert_eq!(error["error_code"], 1007);
    assert_eq!(error["message"], "An internal error occurred");
    server.abort();
}

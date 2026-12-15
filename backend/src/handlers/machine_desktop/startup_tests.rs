use super::*;
use crate::services::{machine_integration_tests as machines, node_owner_service, token_service};
use futures::SinkExt;
use tokio::time::timeout;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message as ClientMessage, client::IntoClientRequest},
};
use uuid::Uuid;

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn upgrade_client(
    f: &mut crate::services::assistant_authority_tests::Fixture,
    node: &Node,
) -> (Client, tokio::task::JoinHandle<()>, String) {
    let session = token_service::create_session(&f.state.db, &f.owner, None, None)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    f.state.config.frontend_url = format!("http://{address}");
    let (public, private) = crate::routes::build_router_with_state(f.state.clone());
    let app = public.merge(private).with_state(f.state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let mut request = format!(
        "ws://{address}/api/v1/assistant/nyxagent/machines/{}/desktop",
        node.id
    )
    .into_client_request()
    .unwrap();
    request
        .headers_mut()
        .insert("origin", f.state.config.frontend_url.parse().unwrap());
    request.headers_mut().insert(
        "cookie",
        format!("nyx_session={}", session.session_token)
            .parse()
            .unwrap(),
    );
    let (socket, response) = connect_async(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 101);
    (socket, server, session.session_id)
}

async fn next(socket: &mut Client) -> ClientMessage {
    timeout(Duration::from_secs(6), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn assert_close(socket: &mut Client, reason: &str) {
    let error: Value = serde_json::from_str(next(socket).await.to_text().unwrap()).unwrap();
    assert_eq!(error["type"], "error");
    assert_eq!(error["code"], reason);
    let ClientMessage::Close(Some(frame)) = next(socket).await else {
        panic!("expected an explicit retryable close");
    };
    assert_eq!(u16::from(frame.code), 1013);
    assert_eq!(frame.reason, reason);
}

#[tokio::test]
async fn machine_desktop_connected_uses_open_snapshot_and_fresh_lease() {
    use crate::services::node_ws_manager::NodeOutboundMessage;
    use nyxid_machine::desktop::{DesktopDeliveryState, DesktopInputRecoveryV1};

    let mut f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture(
            "machine_desktop_recovery",
        )
        .await,
    );
    let mut node = machines::node(&f, &f.owner).await;
    let runtime = Uuid::new_v4().to_string();
    node.machine.as_mut().unwrap().runtime_id = runtime.clone();
    let row = desktop::open(&f.state.db, &f.owner, &node.id, None)
        .await
        .unwrap();
    let snapshot = DesktopInputRecoveryV1::new(
        runtime,
        Uuid::parse_str(&row.session_id).unwrap(),
        DesktopDeliveryState::Uncertain,
    );
    let (sender, mut outbound) = tokio::sync::mpsc::channel(8);
    machines::register_ready_peer(&f.state, &node, sender).await;
    let (mut socket, server, _) = upgrade_client(&mut f, &node).await;
    let open_request = timeout(Duration::from_secs(5), outbound.recv())
        .await
        .unwrap()
        .unwrap();
    let NodeOutboundMessage::Text(text) = open_request else {
        panic!("expected desktop open")
    };
    let request: Request = serde_json::from_str(&text).unwrap();
    assert_eq!(request.operation, Operation::DesktopOpen);
    assert_eq!(request.parameters["session_id"], row.session_id);
    let taken = desktop::take(&f.state.db, &row, "old-viewer")
        .await
        .unwrap();
    desktop::controlled(&f.state.db, &taken, "old-viewer")
        .await
        .unwrap();
    f.state.node_ws_manager.deliver_machine_result(
        &node.id,
        nyxid_machine::Response {
            request_id: request.request_id,
            result: json!({"streaming":true,"input_recovery":snapshot}),
        },
    );
    let connected: Value =
        serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
    assert_eq!(connected["type"], "connected");
    assert_eq!(connected["controller"], "owner");
    assert_eq!(connected["input_recovery"], json!(snapshot));
    assert_eq!(connected["control_wait"]["kind"], "lease_active");
    assert!(
        (1..=40_000).contains(
            &connected["control_wait"]["retry_after_ms"]
                .as_u64()
                .unwrap()
        )
    );
    assert!(!connected.to_string().contains("old-viewer"));

    let heartbeat = timeout(Duration::from_secs(5), outbound.recv())
        .await
        .unwrap()
        .unwrap();
    let NodeOutboundMessage::Text(text) = heartbeat else {
        panic!("expected heartbeat")
    };
    let request: Request = serde_json::from_str(&text).unwrap();
    assert_eq!(request.operation, Operation::DesktopOpen);
    f.state.node_ws_manager.deliver_machine_result(
        &node.id,
        nyxid_machine::Response {
            request_id: request.request_id,
            result: json!({"streaming":true,"input_recovery":snapshot}),
        },
    );
    let heartbeat: Value =
        serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
    assert_eq!(heartbeat["type"], "state");
    assert_eq!(heartbeat["controls"], false);
    assert_eq!(heartbeat["input_recovery"], json!(snapshot));
    assert_eq!(heartbeat["control_wait"]["kind"], "lease_active");
    socket
        .send(ClientMessage::Text(r#"{"type":"take_control"}"#.into()))
        .await
        .unwrap();
    let conflict: Value = serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
    assert_eq!(conflict["code"], "desktop_control_lease_active");
    assert_eq!(conflict["error_code"], 12425);
    assert_eq!(conflict["control_wait"]["kind"], "lease_active");
    assert!(outbound.try_recv().is_err());
    server.abort();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn machine_desktop_refusal_after_take_control_reaches_viewer_in_order() {
    let mut f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture(
            "machine_desktop_refusal_after_control",
        )
        .await,
    );
    let mut node = machines::node(&f, &f.owner).await;
    node.machine.as_mut().unwrap().takeover_correlation = true;
    let (peer, mut requests) = machines::peer(&f, &node, json!({"streaming":true})).await;
    let (mut socket, server, _) = upgrade_client(&mut f, &node).await;
    let connected: Value =
        serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
    assert_eq!(connected["task_handoff_note"], true);
    assert_eq!(connected["takeover_correlation"], true);
    let id = Uuid::parse_str(connected["session_id"].as_str().unwrap()).unwrap();
    socket
        .send(ClientMessage::Text(
            json!({"type":"take_control"}).to_string().into(),
        ))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let request = requests.recv().await.unwrap();
            if request.operation == Operation::DesktopControl {
                assert_eq!(request.parameters["viewer_id"], connected["viewer_id"]);
                assert_eq!(request.parameters["session_id"], connected["session_id"]);
                assert_eq!(request.parameters["owner"], true);
                assert!(request.parameters.get("takeover_id").is_none());
                break;
            }
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let message = next(&mut socket).await;
            if let Ok(text) = message.to_text() {
                let state: Value = serde_json::from_str(text).unwrap();
                if state["type"] == "error" {
                    panic!("controller grant failed");
                }
                if state["type"] == "state" && state["controls"] == true {
                    assert_eq!(state["controller"], "owner");
                    assert_eq!(state["grant_id"], "1");
                    assert!(state.get("takeover_id").is_none());
                    break;
                }
            }
        }
    })
    .await
    .unwrap();

    for (sequence, tool) in [(1, "type_text"), (2, "press_key")] {
        let payload = serde_json::to_vec(&json!({
            "tool": "", "event": "input_error", "input_tool": tool,
            "reason": "redactor_full", "code": 12407, "input_paused": true,
        }))
        .unwrap();
        let frame = Frame {
            kind: Kind::DesktopActivity,
            end: false,
            id,
            sequence,
            bytes: &payload,
        };
        f.state
            .node_ws_manager
            .deliver_desktop_frame(&node.id, &frame, &frame.encode().unwrap());
    }
    timeout(Duration::from_secs(5), async {
        for (sequence, tool) in [(1, "type_text"), (2, "press_key")] {
            loop {
                if let ClientMessage::Binary(bytes) = next(&mut socket).await {
                    let frame = Frame::decode(&bytes).unwrap();
                    assert_eq!(frame.kind, Kind::DesktopActivity);
                    assert_eq!(frame.id, id);
                    assert_eq!(frame.sequence, sequence);
                    let notice: Value = serde_json::from_slice(frame.bytes).unwrap();
                    assert_eq!(notice["input_tool"], tool);
                    assert_eq!(notice["reason"], "redactor_full");
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    let request_id = Uuid::new_v4();
    socket
        .send(ClientMessage::Text(
            json!({
                "type": "hand_back",
                "task_note": {
                    "request_id": request_id, "turn_id": Uuid::new_v4(),
                    "desktop_session_id": id, "text": "Selected the folder.",
                },
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    loop {
        let message = next(&mut socket).await;
        let response: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_ne!(response["type"], "error");
        if response["type"] == "hand_back_note" {
            assert_eq!(response["request_id"], request_id.to_string());
            assert_eq!(response["outcome"], "unavailable");
            assert!(response.get("takeover_id").is_none());
            break;
        }
    }
    let desktop = desktop::get(&f.state.db, &node.id).await.unwrap().unwrap();
    assert_eq!(desktop.status, "agent");
    assert!(desktop.task_note_until.is_none());
    server.abort();
    peer.abort();
    f.state.db.drop().await.unwrap();
}

async fn takeover(socket: &mut Client, id: Value) -> Value {
    socket
        .send(ClientMessage::Text(
            json!({"type":"take_control","takeover_id":id})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    loop {
        let value: Value = serde_json::from_str(next(socket).await.to_text().unwrap()).unwrap();
        if value["type"] == "error" || value["controls"] == true {
            return value;
        }
    }
}

#[tokio::test]
async fn takeover_race_relays_only_the_winner_and_correlates_both_results() {
    use crate::services::node_ws_manager::NodeOutboundMessage;
    let mut f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture("machine_desktop_race")
            .await,
    );
    let mut node = machines::node(&f, &f.owner).await;
    node.machine.as_mut().unwrap().takeover_correlation = true;
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    machines::register_ready_peer(&f.state, &node, tx).await;
    let manager = f.state.node_ws_manager.clone();
    let node_id = node.id.clone();
    let (seen, mut controls) = tokio::sync::mpsc::channel(4);
    let peer = tokio::spawn(async move {
        while let Some(outbound) = rx.recv().await {
            let NodeOutboundMessage::Text(text) = outbound else {
                continue;
            };
            let request: Request = serde_json::from_str(&text).unwrap();
            let params = request.parameters;
            let result = if request.operation == Operation::DesktopControl {
                seen.try_send(params.clone()).unwrap();
                json!({"controller":"owner","takeover_id":params["takeover_id"],
                    "grant_id":params["revision"].to_string()})
            } else {
                json!({"streaming":true})
            };
            manager.deliver_machine_result(
                &node_id,
                nyxid_machine::Response {
                    request_id: request.request_id,
                    result,
                },
            );
        }
    });
    let (mut a, server_a, _) = upgrade_client(&mut f, &node).await;
    let (mut b, server_b, _) = upgrade_client(&mut f, &node).await;
    let left: Value = serde_json::from_str(next(&mut a).await.to_text().unwrap()).unwrap();
    let right: Value = serde_json::from_str(next(&mut b).await.to_text().unwrap()).unwrap();
    assert_eq!(left["takeover_correlation"], true);
    assert_eq!(left["session_id"], right["session_id"]);
    for bad in [
        json!(null),
        json!(42),
        json!("bad"),
        json!("a".repeat(1024)),
    ] {
        let refused = takeover(&mut a, bad).await;
        assert_eq!(refused["type"], "error");
        assert!(refused.get("takeover_id").is_none());
    }
    let id_a = json!(Uuid::new_v4().to_string().to_uppercase());
    let id_b = json!(Uuid::new_v4());
    let (first, second) = tokio::join!(
        takeover(&mut a, id_a.clone()),
        takeover(&mut b, id_b.clone())
    );
    assert_eq!(first["takeover_id"], id_a);
    assert_eq!(second["takeover_id"], id_b);
    let (grant, denied, connected) = if first["type"] == "state" {
        (first, second, left)
    } else {
        (second, first, right)
    };
    let command = controls.try_recv().unwrap();
    assert!(controls.try_recv().is_err());
    assert_eq!(command["viewer_id"], connected["viewer_id"]);
    assert_eq!(command["takeover_id"], grant["takeover_id"]);
    assert_eq!(command["revision"], 1);
    assert_eq!(grant["grant_id"], "1");
    assert_eq!(grant["controls"], true);
    assert_eq!(denied["type"], "error");
    assert!(denied.get("grant_id").is_none());
    server_a.abort();
    server_b.abort();
    peer.abort();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn takeover_rejects_a_mismatched_node_confirmation() {
    let mut f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture(
            "machine_desktop_wrong_ack",
        )
        .await,
    );
    let mut node = machines::node(&f, &f.owner).await;
    node.machine.as_mut().unwrap().takeover_correlation = true;
    let (peer, _requests) = machines::peer(&f, &node,
        json!({"streaming":true, "controller":"owner", "takeover_id":Uuid::new_v4(), "grant_id":"1"})
    ).await;
    let (mut socket, server, _) = upgrade_client(&mut f, &node).await;
    next(&mut socket).await;
    let id = json!(Uuid::new_v4());
    let result = takeover(&mut socket, id.clone()).await;
    assert_eq!(result["type"], "error");
    assert_eq!(result["takeover_id"], id);
    assert!(result.get("grant_id").is_none());
    server.abort();
    peer.abort();
    f.state.db.drop().await.unwrap();
}

#[derive(Clone, Copy)]
enum Resolution {
    Report,
    Replace,
    Expire,
    Revoke,
}

async fn reconnect(resolution: Resolution) {
    let mut f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture("machine_desktop_startup"),
    )
    .await;
    let mut node = machines::node(&f, &f.owner).await;
    let (old, old_peer, _old_requests) =
        machines::peer_before_status(&f, &node, json!({"streaming":true})).await;
    machines::publish_profile(&f.state, &node, &old).await;
    assert!(
        node_owner_service::release(&f.state.db, &old)
            .await
            .unwrap()
    );
    assert!(
        f.state
            .node_ws_manager
            .unregister_connection_if(&node.id, &old.connection_id)
    );
    let (fence, peer, mut requests) =
        machines::peer_before_status(&f, &node, json!({"streaming":true})).await;
    let (mut socket, server, login_id) = upgrade_client(&mut f, &node).await;
    let starting: Value = serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
    assert_eq!(
        starting,
        json!({"type":"starting","code":"node_starting","retry_after_ms":1000})
    );
    assert!(requests.try_recv().is_err());
    match resolution {
        Resolution::Report => {
            node.machine.as_mut().unwrap().owner_paste_chunks = true;
            machines::publish_profile(&f.state, &node, &fence).await;
            let connected: Value =
                serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
            assert_eq!(connected["type"], "connected");
            assert_eq!(connected["owner_paste_chunks"], true);
            let open = timeout(Duration::from_secs(5), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(open.operation, Operation::DesktopOpen);
            let frame = Frame {
                kind: Kind::Desktop,
                end: false,
                id: Uuid::parse_str(connected["session_id"].as_str().unwrap()).unwrap(),
                sequence: 1,
                bytes: &[1, 2, 3],
            };
            let encoded = frame.encode().unwrap();
            f.state
                .node_ws_manager
                .deliver_desktop_frame(&node.id, &frame, &encoded);
            timeout(Duration::from_secs(5), async {
                loop {
                    if let ClientMessage::Binary(data) = next(&mut socket).await {
                        assert_eq!(data.as_ref(), encoded.as_slice());
                        break;
                    }
                }
            })
            .await
            .unwrap();
        }
        Resolution::Replace => {
            // The replacement claims ownership and swaps the registered connection
            // before the displaced connection's fenced cleanup runs.
            let (replacement, new_peer, mut new_requests) =
                machines::peer_before_status(&f, &node, json!({"streaming":true})).await;
            assert!(
                !f.state
                    .node_ws_manager
                    .unregister_connection_if(&node.id, &fence.connection_id)
            );
            assert!(
                !node_owner_service::release(&f.state.db, &fence)
                    .await
                    .unwrap()
            );
            machines::publish_profile(&f.state, &node, &replacement).await;
            assert_close(&mut socket, "node_connection_changed").await;
            assert!(new_requests.try_recv().is_err());
            new_peer.abort();
        }
        Resolution::Revoke => {
            f.state
                .db
                .collection::<mongodb::bson::Document>("sessions")
                .update_one(
                    mongodb::bson::doc! {"_id": login_id},
                    mongodb::bson::doc! {"$set": {"revoked": true}},
                )
                .await
                .unwrap();
            machines::publish_profile(&f.state, &node, &fence).await;
            let ClientMessage::Close(Some(frame)) = next(&mut socket).await else {
                panic!("revoked viewer must receive a policy close");
            };
            assert_eq!(u16::from(frame.code), 1008);
            assert!(requests.try_recv().is_err());
        }
        Resolution::Expire => assert_close(&mut socket, "node_starting").await,
    }
    drop(socket);
    server.abort();
    old_peer.abort();
    peer.abort();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn machine_desktop_startup_resolves_on_the_same_socket() {
    reconnect(Resolution::Report).await;
}

#[tokio::test]
async fn machine_desktop_startup_does_not_retarget_a_replacement() {
    reconnect(Resolution::Replace).await;
}

#[tokio::test]
async fn machine_desktop_startup_expires_with_a_typed_close() {
    reconnect(Resolution::Expire).await;
}

#[tokio::test]
async fn machine_desktop_startup_rechecks_session_before_open() {
    reconnect(Resolution::Revoke).await;
}

#[tokio::test]
async fn machine_desktop_startup_overflow_closes_without_declaring_connected() {
    use crate::services::{
        machine_desktop_relay::{OVERFLOW_CODE, OVERFLOW_MESSAGE},
        node_ws_manager::NodeOutboundMessage,
    };
    let mut f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture(
            "machine_desktop_setup_overflow",
        ),
    )
    .await;
    let node = machines::node(&f, &f.owner).await;
    let (sender, mut requests) = tokio::sync::mpsc::channel(4);
    machines::register_ready_peer(&f.state, &node, sender).await;
    let (mut socket, server, _) = upgrade_client(&mut f, &node).await;
    let NodeOutboundMessage::Text(request) = timeout(Duration::from_secs(5), requests.recv())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected the initial desktop open");
    };
    let request: Request = serde_json::from_str(&request).unwrap();
    assert_eq!(request.operation, Operation::DesktopOpen);
    let id = Uuid::parse_str(request.parameters["session_id"].as_str().unwrap()).unwrap();

    // The unanswered Open holds startup while the existing subscription fills.
    for sequence in 1..=33 {
        let frame = Frame {
            kind: Kind::DesktopActivity,
            end: false,
            id,
            sequence,
            bytes: br#"{"tool":"move_cursor"}"#,
        };
        f.state
            .node_ws_manager
            .deliver_desktop_frame(&node.id, &frame, &frame.encode().unwrap());
    }

    let error: Value = serde_json::from_str(next(&mut socket).await.to_text().unwrap()).unwrap();
    assert_eq!(
        error,
        json!({"type":"error", "code":OVERFLOW_CODE, "message":OVERFLOW_MESSAGE})
    );
    let ClientMessage::Close(Some(close)) = next(&mut socket).await else {
        panic!("expected explicit overflow close");
    };
    assert_eq!(u16::from(close.code), 1008);
    assert_eq!(close.reason, OVERFLOW_MESSAGE);
    assert!(requests.try_recv().is_err());
    server.abort();
    f.state.db.drop().await.unwrap();
}

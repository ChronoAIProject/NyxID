use super::*;
use crate::services::machine_desktop_relay::{
    DesktopRelayEnd, DesktopWriter, OVERFLOW_MESSAGE, WRITE_BUDGET,
};
use tokio::time::timeout;

pub(super) async fn relay(
    state: AppState,
    node: Node,
    mut row: MachineDesktop,
    requester: String,
    session_id: Option<uuid::Uuid>,
    secret: zeroize::Zeroizing<Vec<u8>>,
    mut socket: WebSocket,
) {
    let viewer = uuid::Uuid::new_v4().to_string();
    let mut started = false;
    let mut node_exchange_ended = false;
    let mut relay_failure = None;
    let mut writer = DesktopWriter::default();
    let authority = DesktopAuthority::new(&state, &requester, session_id, &row);
    // Resource/session checks stay independent of every setup and I/O await.
    let authority_ended = async {
        let mut interval = tokio::time::interval(AUTHORITY_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if authority.check().await.is_err() {
                return;
            }
        }
    };
    // No subscription or node effect may race the first successful check.
    if authority.check().await.is_err() {
        close_authority(&mut socket).await;
        return;
    }
    let authority_failed = tokio::select! {
        biased;
        _ = authority_ended => true,
        _ = async {
    let Ok(mut frames) = state
        .node_dispatch
        .open_machine_desktop(&node.id, &row.session_id)
        .await
    else {
        node_exchange_ended = true;
        return;
    };
    let terminal = frames.terminal();
    let viewing = async {
    if authority.command(
        Operation::DesktopOpen,
        json!({"display":row.display,"session_id":row.session_id,"context_id":row.context_id,"refresh_frame":true}),
        &secret,
    )
    .await
    .is_err()
    {
        node_exchange_ended = true;
        return;
    }
    audit(&state, &row, "session_start");
    started = true;
    if !send_view_json(&mut writer,
        &mut socket,
        json!({
            "type":"connected",
            "name":node.name,
            "viewer_id":viewer,
            "display":row.display,"session_id":row.session_id,
            "controller":row.status,
            "reason":row.reason
        }),
    )
    .await
    {
        return;
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut controls = false;
    let mut last_input = 0u64;
    let mut last_refresh = Instant::now() - Duration::from_secs(1);
    let mut quota = (Instant::now(), 0usize);
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if authority.check().await.is_err() {
                    break;
                }
                let Ok(Some(current)) = desktop::get(&state.db, &row.id).await else {
                    break;
                };
                if current.session_id != row.session_id || current.user_id != row.user_id {
                    break;
                }
                controls = current.status == "owner" && current.controller.as_deref() == Some(viewer.as_str());
                row = current;
                if desktop::touch(&state.db, &row).await.is_err() {
                    break;
                }
                if controls && desktop::refresh(&state.db, &row, &viewer).await.is_err() {
                    break;
                }
                if authority.command(
                    Operation::DesktopOpen,
                    json!({"display":row.display,"session_id":row.session_id,"context_id":row.context_id}),
                    &secret,
                )
                .await
                .is_err()
                {
                    node_exchange_ended = true;
                    break;
                }
                if !send_view_json(&mut writer,
                    &mut socket,
                    json!({
                        "type":"state",
                        "controller":row.status,
                        "controls":controls,
                        "reason":row.reason
                    }),
                )
                .await
                {
                    break;
                }
            },
            frame = frames.recv() => match frame {
                Ok(bytes) => {
                    if authority.fresh().await.is_err() || terminal.ended().is_some() { break; }
                    if writer.send(socket.send(Message::Binary(bytes.as_ref().clone().into()))).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            },
            incoming = socket.next() => {
                let Some(Ok(message)) = incoming else {
                    break;
                };
                if terminal.ended().is_some() { break; }
                match message {
                    Message::Binary(bytes) => {
                        if !controls {
                            continue;
                        }
                        let Ok(frame) = Frame::decode(&bytes) else {
                            break;
                        };
                        if frame.kind != Kind::Input
                            || frame.id.to_string() != row.session_id
                            || frame.sequence <= last_input
                        {
                            break;
                        }
                        if quota.0.elapsed() >= Duration::from_secs(1) {
                            quota = (Instant::now(), 0);
                        }
                        quota.1 += 1;
                        if quota.1 > 90 {
                            continue;
                        }
                        last_input = frame.sequence;
                        let Ok(mut parameters) = serde_json::from_slice::<Value>(frame.bytes) else {
                            break;
                        };
                        if !parameters.is_object() {
                            break;
                        }
                        if authorized_message(&state, &node, &requester, &row, &parameters)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        if authority.fresh().await.is_err() { break; }
                        parameters["display"] = json!(row.display);
                        parameters["session_id"] = json!(row.session_id);
                        parameters["context_id"] = json!(row.context_id);
                        parameters["viewer_id"] = json!(viewer);
                        parameters["revision"] = json!(row.revision);
                        let request = signed(&node.id, Operation::DesktopInput, parameters, &secret);
                        let Ok(payload) = serde_json::to_vec(&request) else {
                            break;
                        };
                        let Ok(frame) = (Frame {
                            kind: Kind::Input,
                            end: false,
                            id: frame.id,
                            sequence: frame.sequence,
                            bytes: &payload,
                        })
                        .encode() else {
                            break;
                        };
                        if frames.send_input(&state.node_dispatch, frame)
                            .is_err()
                        {
                            node_exchange_ended = true;
                            break;
                        }
                    }
                    Message::Text(text) => {
                        let Ok(input) = serde_json::from_str::<Value>(&text) else {
                            break;
                        };
                        let result: AppResult<()> = async {
                            authorized_message(
                                &state,
                                &node,
                                &requester,
                                &row,
                                &input,
                            )
                            .await?;
                            authority.fresh().await?;
                            if terminal.ended().is_some() {
                                return Err(AppError::NodeOffline("Desktop relay unavailable".into()));
                            }
                            match input["type"].as_str() {
                                Some("refresh_frame") => {
                                    if last_refresh.elapsed() >= Duration::from_secs(1) {
                                        authority.command(
                                            Operation::DesktopOpen,
                                            json!({
                                                "display": row.display,
                                                "session_id": row.session_id,
                                                "context_id": row.context_id,
                                                "refresh_frame": true,
                                            }),
                                            &secret,
                                        )
                                        .await?;
                                        last_refresh = Instant::now();
                                    }
                                }
                                Some("take_control") => {
                                    row = desktop::take(&state.db, &row, &viewer).await?;
                                    if let Some(id) = &row.conversation_id {
                                        engine::request_stop(&state.db, &row.user_id, id).await?;
                                    }
                                    authority.command(
                                        Operation::DesktopControl,
                                        json!({
                                            "display":row.display,"session_id":row.session_id,
                                            "context_id":row.context_id,
                                            "owner":true,
                                            "viewer_id":viewer,
                                            "revision":row.revision
                                        }),
                                        &secret,
                                    )
                                    .await?;
                                    row = desktop::controlled(&state.db, &row, &viewer).await?;
                                    // The owner took control: no causing agent turn.
                                    watch(
                                        &state,
                                        &row,
                                        &crate::services::nyxbot_watch_service::ReportProvenance::LEGACY,
                                    )
                                    .await?;
                                    controls = true;
                                    audit(&state, &row, "owner_control");
                                }
                                Some("hand_back") if controls => {
                                    row = desktop::release(
                                        &state.db,
                                        &row,
                                        &viewer,
                                        input["note"].as_str().unwrap_or_default(),
                                    )
                                    .await?;
                                    authority.command(
                                        Operation::DesktopControl,
                                        json!({
                                            "display":row.display,"session_id":row.session_id,
                                            "context_id":row.context_id,
                                            "owner":false,
                                            "viewer_id":viewer,
                                            "revision":row.revision
                                        }),
                                        &secret,
                                    )
                                    .await?;
                                    row = desktop::returned(&state.db, &row).await?;
                                    controls = false;
                                    audit(&state, &row, "agent_control");
                                    super::super::nyxbot::process_watches(&state).await?;
                                }
                                Some("stop") => {
                                    stop(&state, &row).await?;
                                }
                                _ => return Err(AppError::MachineNotAllowed),
                            }
                            Ok(())
                        }
                        .await;
                        let value = match result {
                            Ok(()) => json!({
                                "type":"state",
                                "controller":row.status,
                                "controls":controls,
                                "reason":row.reason
                            }),
                            Err(AppError::ValidationError(message)) => json!({
                                "type":"error", "message":message
                            }),
                            Err(AppError::NodeOffline(_)) => {
                                node_exchange_ended = true;
                                break;
                            }
                            Err(_) => json!({
                                "type":"error",
                                "message":"The control change could not finish. Refresh the panel and try again; the agent remains paused during an incomplete takeover."
                            }),
                        };
                        if !send_view_json(&mut writer, &mut socket, value).await {
                            break;
                        }
                    }
                    Message::Ping(bytes) => {
                        if writer.send(socket.send(Message::Pong(bytes))).await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) => {}
                    Message::Close(_) => break,
                }
            }
        }
    }
    };
    let end = tokio::select! {
        biased;
        end = terminal.clone().wait() => Some(end),
        () = viewing => terminal.ended(),
    };
    match end {
        Some(DesktopRelayEnd::UpstreamClosed) => node_exchange_ended = true,
        Some(end) => relay_failure = Some(end),
        None => {}
    }
        } => false,
    };
    if !writer.can_close() {
        if started {
            audit(&state, &row, "session_end");
        }
        return;
    }
    if authority_failed || authority.failed.load(std::sync::atomic::Ordering::Relaxed) {
        close_authority(&mut socket).await;
    } else if let Some(end) = relay_failure {
        close_relay(&mut socket, end).await;
    } else if node_exchange_ended
        && tokio::time::timeout(
            AUTHORITY_TIMEOUT,
            state.node_dispatch.confirms_node_offline(&node.id),
        )
        .await
        .unwrap_or(false)
    {
        if authority.fresh().await.is_err() {
            close_authority(&mut socket).await;
        } else {
            close_node_offline(&mut socket).await;
        }
    }
    if started {
        audit(&state, &row, "session_end");
    }
}

async fn close_node_offline(socket: &mut WebSocket) {
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        if socket
            .send(Message::Text(
                json!({"type":"error","code":"node_offline"})
                    .to_string()
                    .into(),
            ))
            .await
            .is_ok()
        {
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1013,
                    reason: "node_offline".into(),
                })))
                .await;
        }
    })
    .await;
}

async fn close_authority(socket: &mut WebSocket) {
    let _ = tokio::time::timeout(
        Duration::from_secs(3),
        socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code: 1008,
            reason: "Desktop session ended".into(),
        }))),
    )
    .await;
}

async fn send_view_json(writer: &mut DesktopWriter, socket: &mut WebSocket, value: Value) -> bool {
    writer
        .send(socket.send(Message::Text(value.to_string().into())))
        .await
        .is_ok()
}

async fn close_relay(socket: &mut WebSocket, end: DesktopRelayEnd) {
    let message = match end {
        DesktopRelayEnd::Overflow => OVERFLOW_MESSAGE,
        _ => "The desktop connection was interrupted. Review the remote state before reconnecting.",
    };
    let _ = timeout(WRITE_BUDGET, async {
        let error = json!({"type":"error", "code":end.code(), "message":message});
        if socket
            .send(Message::Text(error.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        let _ = socket
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1008,
                reason: message.into(),
            })))
            .await;
    })
    .await;
}

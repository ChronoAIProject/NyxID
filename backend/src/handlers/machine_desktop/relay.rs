use super::recovery::{attach_snapshot, typed_error, viewer_frame};
use super::*;
use crate::services::machine_desktop_relay::{
    DesktopRelayEnd, DesktopWriter, OVERFLOW_MESSAGE, WRITE_BUDGET,
};
use nyxid_machine::desktop::DesktopInputRecoveryV1;
use std::time::Instant;
use tokio::time::timeout;

pub(super) async fn send_json(socket: &mut WebSocket, value: Value) -> bool {
    send_view_json(&mut DesktopWriter::default(), socket, value).await
}

fn state_message(
    row: &MachineDesktop,
    viewer: &str,
    controls: bool,
    correlated: bool,
    snapshot: Option<DesktopInputRecoveryV1>,
) -> Value {
    let mut state = attach_snapshot(
        json!({
            "type": "state",
            "controller": row.status,
            "controls": controls,
            "reason": row.reason,
            "control_wait": desktop::control_wait(row, viewer, Utc::now()),
        }),
        snapshot,
    );
    if correlated && row.status == "owner" {
        state["grant_id"] = json!(row.revision.to_string());
    }
    state
}

pub(super) async fn relay(
    state: AppState,
    node: Node,
    mut row: MachineDesktop,
    auth: AuthUser,
    conversation: Option<String>,
    secret: zeroize::Zeroizing<Vec<u8>>,
    mut socket: WebSocket,
) {
    let requester = auth.user_id.to_string();
    let viewer = uuid::Uuid::new_v4().to_string();
    let mut started = false;
    let mut node_exchange_ended = false;
    let mut setup_failure = None;
    let mut relay_failure = None;
    let mut writer = DesktopWriter::default();
    let mut admitted = None;
    let authority = DesktopAuthority::new(&state, &requester, auth.session_id, &row);
    let mut note_result: Option<(Note, Outcome)> = None;
    // Resource/session checks stay independent of every setup and I/O await.
    let authority_ended = async {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + AUTHORITY_INTERVAL,
            AUTHORITY_INTERVAL,
        );
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if authority.check().await.is_err() {
                return;
            }
        }
    };
    let authority_failed = tokio::select! {
        biased;
        _ = authority_ended => true,
        _ = async {
    let startup::OpenedDesktop { ready, stream: mut frames, input_recovery } =
        match startup::open(&authority, &mut socket, &secret).await {
        Ok(opened) => opened,
        Err(failure) => {
            setup_failure = Some(failure);
            return;
        }
    };
    let ready = admitted.insert(ready);
    let terminal = frames.terminal();
    let viewing = async {
    let Ok(Some(current)) = desktop::current_row(&state.db, &row).await else {
        setup_failure = Some(startup::Failure::Policy);
        return;
    };
    row = current;
    audit(&state, &row, "session_start");
    started = true;
    if !send_view_json(&mut writer,
        &mut socket,
        attach_snapshot(json!({
            "type":"connected",
            "task_handoff_note":true,
            "name":node.name,
            "viewer_id":viewer,
            "display":row.display,"session_id":row.session_id,
            "controller":row.status,
            "owner_paste_chunks":ready.owner_paste_chunks,
            "takeover_correlation":ready.takeover_correlation,
            "reason":row.reason,
            "control_wait":desktop::control_wait(&row, &viewer, Utc::now()),
        }), input_recovery),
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
    let (note_ready, mut note_replies) = tokio::sync::mpsc::channel::<(Note, Outcome)>(1);
    loop {
        tokio::select! {
            Some((note, outcome)) = note_replies.recv() => {
                let request_id = note.request_id;
                note_result = Some((note, outcome));
                if !send_view_json(&mut writer, &mut socket, json!({
                    "type":"hand_back_note", "request_id":request_id, "outcome":outcome,
                })).await {
                    break;
                }
            },
            _ = heartbeat.tick() => {
                if authority.check().await.is_err() {
                    break;
                }
                let Ok(Some(current)) = desktop::current_row(&state.db, &row).await else {
                    break;
                };
                controls = current.status == "owner" && current.controller.as_deref() == Some(viewer.as_str());
                row = current;
                if desktop::touch(&state.db, &row).await.is_err() {
                    break;
                }
                if controls {
                    match desktop::refresh(&state.db, &row, &viewer).await {
                        Ok(Some(expires)) => row.controller_expires_at = Some(expires),
                        Ok(None) => {
                            controls = false;
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                let snapshot = match authority.command(
                    ready, Operation::DesktopOpen,
                    json!({"display":row.display,"session_id":row.session_id,"context_id":row.context_id}),
                    &secret,
                )
                .await
                {
                    Ok(snapshot) => snapshot,
                    Err(_) => {
                        node_exchange_ended = true;
                        break;
                    }
                };
                if !send_view_json(&mut writer,
                    &mut socket,
                    state_message(&row, &viewer, controls, ready.takeover_correlation, snapshot),
                )
                .await
                {
                    break;
                }
            },
            frame = frames.recv() => match frame {
                Ok(bytes) => {
                    if authority.fresh().await.is_err() || terminal.ended().is_some() { break; }
                    let Some(bytes) = viewer_frame(bytes.as_ref(), &ready.runtime_id) else { break; };
                    if writer.send(socket.send(Message::Binary(bytes.into_owned().into()))).await.is_err() {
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
                        if frames.send_input(&state.node_dispatch, frame).is_err()
                        {
                            node_exchange_ended = true;
                            break;
                        }
                    }
                    Message::Text(text) => {
                        let Ok(input) = serde_json::from_str::<Value>(&text) else {
                            break;
                        };
                        let incoming_note = input.get("task_note")
                            .and_then(|note| serde_json::from_value::<Note>(note.clone()).ok());
                        let mut reply_note = None;
                        let takeover_id = if input["type"] == "take_control" {
                            nyxid_machine::desktop::takeover_id(&input["takeover_id"])
                        } else {
                            None
                        };
                        let result: AppResult<Option<DesktopInputRecoveryV1>> = async {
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
                                        let snapshot = authority.command(
                                            ready, Operation::DesktopOpen,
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
                                        return Ok(snapshot);
                                    }
                                }
                                Some("take_control") => {
                                    if input.get("takeover_id").is_some() && takeover_id.is_none() {
                                        return Err(AppError::ValidationError("Invalid takeover ID".into()));
                                    }
                                    row = desktop::take(&state.db, &row, &viewer).await?;
                                    controls = false;
                                    let source_turn = if let Some(id) = &row.conversation_id {
                                        let current = engine::get(&state.db, &row.user_id, id).await?;
                                        let source = handoff::source_turn(&current, &row);
                                        engine::machine_handoff(&state.db, &current, &node.name, false).await?;
                                        source
                                    } else { None };
                                    let mut parameters = json!({
                                        "display":row.display,"session_id":row.session_id,
                                        "context_id":row.context_id,
                                        "owner":true,
                                        "viewer_id":viewer,
                                        "revision":row.revision
                                    });
                                    if let Some(id) = takeover_id {
                                        parameters["takeover_id"] = json!(id);
                                    }
                                    authority.command(
                                        ready, Operation::DesktopControl, parameters, &secret,
                                    ).await?;
                                    row = desktop::controlled(&state.db, &row, &viewer).await?;
                                    watch_source(
                                        &state,
                                        &row,
                                        &crate::services::nyxbot_watch_service::ReportProvenance::LEGACY,
                                        source_turn.as_deref(),
                                    )
                                    .await?;
                                    // Match the immediately preceding request even if it
                                    // arrived between the viewer's last heartbeat and takeover.
                                    let _ = bind_requested_watch(&state, &row).await;
                                    controls = true;
                                    audit(&state, &row, "owner_control");
                                }
                                Some("hand_back") if controls => {
                                    let task_note = input.get("task_note");
                                    let note = incoming_note.as_ref();
                                    let valid = note.is_some_and(|note| note.valid() && note.desktop_session_id.to_string() == row.session_id)
                                        && conversation.is_some()
                                        && conversation == row.conversation_id
                                        && requester == row.user_id;
                                    row = if task_note.is_some() {
                                        desktop::release_with_note_window(
                                            &state.db, &row, &viewer, "",
                                            valid.then(|| Utc::now() + chrono::Duration::seconds(45)),
                                        ).await?
                                    } else {
                                        desktop::release(
                                            &state.db, &row, &viewer,
                                            input["note"].as_str().unwrap_or_default(),
                                        ).await?
                                    };
                                    controls = false;
                                    authority.command(
                                        ready, Operation::DesktopControl,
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
                                    audit(&state, &row, "agent_control");
                                    if let Some(note) = note {
                                        // Delivery survives a closed socket or a failed state reply.
                                        task_note::start(&state, &auth, &row, note.clone(), valid, note_ready.clone());
                                    } else {
                                        super::super::nyxbot::process_watches(&state).await?;
                                    }
                                }
                                Some("hand_back_note_status") | Some("hand_back") if input.get("task_note").is_some() => {
                                    let Some(note) = incoming_note.as_ref() else {
                                        return Err(AppError::MachineNotAllowed);
                                    };
                                    if requester != row.user_id || conversation.is_none()
                                        || conversation != row.conversation_id
                                        || note.desktop_session_id.to_string() != row.session_id
                                    {
                                        return Err(AppError::MachineNotAllowed);
                                    }
                                    engine::get_public(&state.db, &requester, conversation.as_deref()
                                        .ok_or(AppError::MachineNotAllowed)?).await?;
                                    let outcome = if let Some((previous, outcome)) = note_result.as_ref()
                                        .filter(|(previous, _)| previous.request_id == note.request_id)
                                    {
                                        if previous != note {
                                            Outcome::Conflict
                                        } else if matches!(outcome, Outcome::Unconfirmed) {
                                            task_note::recorded(&state, &row, note.clone()).await
                                        } else {
                                            *outcome
                                        }
                                    } else {
                                        task_note::recorded(&state, &row, note.clone()).await
                                    };
                                    reply_note = Some((note.request_id, outcome));
                                }
                                Some("stop") => {
                                    stop(&state, &row).await?;
                                }
                                _ => return Err(AppError::MachineNotAllowed),
                            }
                            Ok(None)
                        }
                        .await;
                        if result.is_err() && input["type"].as_str() == Some("hand_back")
                            && let Some(note) = incoming_note
                        {
                            reply_note = Some((note.request_id, Outcome::Failed));
                        }
                        let mut value = match result {
                            Ok(snapshot) => state_message(&row, &viewer, controls, ready.takeover_correlation, snapshot),
                            Err(AppError::ValidationError(message)) => json!({
                                "type":"error", "message":message
                            }),
                            Err(AppError::NodeOffline(_)) => {
                                node_exchange_ended = true;
                                break;
                            }
                            Err(error) => typed_error(&error).unwrap_or_else(|| json!({
                                "type":"error",
                                "message":"The control change could not finish. Refresh the panel and try again; the agent remains paused during an incomplete takeover."
                            })),
                        };
                        if let Some(id) = takeover_id {
                            value["takeover_id"] = json!(id);
                        }
                        if !send_view_json(&mut writer, &mut socket, value).await {
                            break;
                        }
                        if let Some((request_id, outcome)) = reply_note
                            && !send_view_json(&mut writer, &mut socket, json!({
                                "type":"hand_back_note",
                                "request_id":request_id,
                                "outcome":outcome
                            })).await
                        {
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
    if writer.can_close() {
        if let Some(failure) = setup_failure {
            startup::close(&mut socket, failure).await;
        } else if authority_failed || authority.failed() {
            startup::close(&mut socket, startup::Failure::Policy).await;
        } else if let Some(end) = relay_failure {
            close_relay(&mut socket, end).await;
        } else if node_exchange_ended && let Some(ready) = admitted.as_ref() {
            startup::close_exchange(&authority, &mut socket, ready).await;
        }
    }
    if started {
        audit(&state, &row, "session_end");
    }
}

async fn send_view_json(writer: &mut DesktopWriter, socket: &mut WebSocket, value: Value) -> bool {
    writer
        .send(socket.send(Message::Text(value.to_string().into())))
        .await
        .is_ok()
}

pub(super) async fn close_relay(socket: &mut WebSocket, end: DesktopRelayEnd) {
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

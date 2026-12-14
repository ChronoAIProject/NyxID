use super::*;
use crate::services::{
    machine_desktop_admission::{
        self as admission, DesktopAdmission, DesktopSelection, ReadyDesktop, STARTUP_BUDGET,
    },
    machine_desktop_relay::DesktopRelayEnd,
    node_dispatch::DesktopStream,
};
use nyxid_machine::desktop::DesktopInputRecoveryV1;
use tokio::time::{Instant, timeout, timeout_at};

const RETRY_AFTER_MS: u16 = 1000;

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    Starting,
    Replaced,
    Offline,
    Policy,
    Unavailable,
    Disconnected,
    Relay(DesktopRelayEnd),
}

impl Failure {
    fn from_access(error: AppError) -> Self {
        match error {
            AppError::Unauthorized(_)
            | AppError::MachineNotAllowed
            | AppError::MachineAuthorityUnsupported
            | AppError::MachineCapabilityDisabled => Self::Policy,
            _ => Self::Unavailable,
        }
    }

    fn wire(self) -> Option<(u16, &'static str)> {
        match self {
            Self::Starting => Some((1013, "node_starting")),
            Self::Replaced => Some((1013, "node_connection_changed")),
            Self::Offline => Some((1013, "node_offline")),
            Self::Policy => Some((1008, "Desktop session ended")),
            Self::Unavailable => Some((1011, "desktop_unavailable")),
            Self::Disconnected | Self::Relay(_) => None,
        }
    }
}

fn selection(row: &MachineDesktop) -> DesktopSelection {
    DesktopSelection {
        display: row.display,
        separated: row.context_id.is_some(),
    }
}

async fn wait(
    authority: &DesktopAuthority<'_>,
    socket: &mut WebSocket,
    fence: &crate::services::node_owner_service::NodeOwnerFence,
) -> Result<ReadyDesktop, Failure> {
    let deadline = Instant::now() + STARTUP_BUDGET;
    let row = &authority.identity;
    let db = &authority.state.db;
    let notice = json!({"type":"starting","code":"node_starting","retry_after_ms":RETRY_AFTER_MS});
    match timeout_at(deadline, send_json(socket, notice)).await {
        Ok(true) => {}
        Ok(false) => return Err(Failure::Disconnected),
        Err(_) => return Err(Failure::Unavailable),
    }
    let outcome = tokio::select! {
        biased;
        () = browser_left(socket) => return Err(Failure::Disconnected),
        result = admission::wait_for_profile(deadline, fence, || {
            admission::read(db, &row.node_id, selection(row), Some(fence))
        }) => result,
    };
    // Recheck all authority before revealing a terminal startup outcome or
    // opening a desktop. The first check alone cannot authorize a delayed open.
    let node = authority
        .check_node(false)
        .await
        .map_err(Failure::from_access)?;
    let current = admission::classify(Some(&node), selection(row), Some(fence));
    let observed = outcome.map_err(Failure::from_access)?;
    let ready = require_ready(current)?;
    // A profile arriving after the deadline belongs to the next attempt.
    require_ready(observed)?;
    Ok(ready)
}

async fn browser_left(socket: &mut WebSocket) {
    while let Some(Ok(message)) = socket.next().await {
        if matches!(message, Message::Close(_)) {
            break;
        }
    }
}

fn require_ready(admission: DesktopAdmission) -> Result<ReadyDesktop, Failure> {
    match admission {
        DesktopAdmission::Ready(ready) => Ok(ready),
        DesktopAdmission::Starting(_) => Err(Failure::Starting),
        DesktopAdmission::Offline => Err(Failure::Offline),
        DesktopAdmission::Replaced => Err(Failure::Replaced),
        DesktopAdmission::Refused => Err(Failure::Policy),
    }
}

pub(super) struct OpenedDesktop {
    pub(super) ready: ReadyDesktop,
    pub(super) stream: DesktopStream,
    pub(super) input_recovery: Option<DesktopInputRecoveryV1>,
}

pub(super) async fn open(
    authority: &DesktopAuthority<'_>,
    socket: &mut WebSocket,
    secret: &[u8],
) -> Result<OpenedDesktop, Failure> {
    let row = &authority.identity;
    let at = Instant::now();
    let node = authority
        .check_node(false)
        .await
        .map_err(Failure::from_access)?;
    let ready = match admission::classify(Some(&node), selection(row), None) {
        DesktopAdmission::Starting(fence) => {
            let result = wait(authority, socket, &fence).await;
            tracing::debug!(node_id = %row.node_id, connection_id = %fence.connection_id,
                phase = "profile_wait", outcome = ?result.as_ref().err(), elapsed_ms = at.elapsed().as_millis(),
                "desktop profile wait finished");
            result?
        }
        other => require_ready(other)?,
    };
    let setup = async {
        let stream = authority
            .state
            .node_dispatch
            .open_machine_desktop_on(&ready, &row.session_id)
            .await
            .map_err(|_| None)?;
        let terminal = stream.terminal();
        let opened = tokio::select! {
            biased;
            end = terminal.clone().wait() => return Err(Some(end)),
            result = authority.command(&ready, Operation::DesktopOpen, json!({
                "display":row.display, "session_id":row.session_id, "context_id":row.context_id,
                "refresh_frame":true
            }), secret) => result,
        };
        if let Some(end) = terminal.ended() {
            return Err(Some(end));
        }
        let snapshot = opened.map_err(|_| None)?;
        Ok((stream, snapshot))
    };
    let stream = tokio::select! {
        biased;
        () = browser_left(socket) => return Err(Failure::Disconnected),
        result = setup => result,
    };
    match stream {
        Ok((stream, input_recovery)) => {
            tracing::debug!(node_id = %row.node_id, connection_id = %ready.fence().connection_id,
                phase = "open_ack", elapsed_ms = at.elapsed().as_millis(), "desktop opened");
            Ok(OpenedDesktop {
                ready,
                stream,
                input_recovery,
            })
        }
        Err(Some(end)) if end != DesktopRelayEnd::UpstreamClosed => Err(Failure::Relay(end)),
        Err(_) => {
            let failure = exchange_failure(authority, &ready).await;
            tracing::debug!(node_id = %row.node_id, connection_id = %ready.fence().connection_id,
                phase = "setup", outcome = ?failure, elapsed_ms = at.elapsed().as_millis(),
                "desktop setup ended");
            Err(failure)
        }
    }
}

async fn exchange_failure(authority: &DesktopAuthority<'_>, ready: &ReadyDesktop) -> Failure {
    let node = match authority.check_node(false).await {
        Ok(node) => node,
        Err(error) => return Failure::from_access(error),
    };
    match ready.revalidate(Some(&node)) {
        DesktopAdmission::Offline => Failure::Offline,
        DesktopAdmission::Replaced => Failure::Replaced,
        DesktopAdmission::Refused => Failure::Policy,
        DesktopAdmission::Ready(_) | DesktopAdmission::Starting(_) => {
            // A transport error alone cannot prove an offline node. A missing
            // local socket for our own live lease can confirm it.
            let dispatch = &authority.state.node_dispatch;
            if dispatch.desktop_owner_disconnected(ready) {
                Failure::Offline
            } else {
                Failure::Unavailable
            }
        }
    }
}

pub(super) async fn close_exchange(
    authority: &DesktopAuthority<'_>,
    socket: &mut WebSocket,
    ready: &ReadyDesktop,
) {
    close(socket, exchange_failure(authority, ready).await).await;
}

pub(super) async fn close(socket: &mut WebSocket, failure: Failure) {
    if let Failure::Relay(end) = failure {
        super::relay::close_relay(socket, end).await;
        return;
    }
    let Some((code, reason)) = failure.wire() else {
        return;
    };
    let _ = timeout(Duration::from_secs(3), async {
        if code != 1008 {
            let mut error = json!({"type":"error","code":reason});
            if matches!(failure, Failure::Starting) {
                error["retry_after_ms"] = json!(RETRY_AFTER_MS);
            }
            if !send_json(socket, error).await {
                return;
            }
        }
        let _ = socket
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code,
                reason: reason.into(),
            })))
            .await;
    })
    .await;
}

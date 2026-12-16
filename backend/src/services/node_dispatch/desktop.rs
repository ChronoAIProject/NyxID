use super::duplex_handshake::OwnerSocket;
use super::*;
use crate::services::{
    machine_desktop_admission::{DesktopAdmission, ReadyDesktop},
    machine_desktop_relay::{
        DesktopReceiver, DesktopRelayEnd, DesktopRelayHub, DesktopTerminal, DesktopWriter,
        WRITE_BUDGET,
    },
};
use tokio::time::timeout;
use uuid::Uuid;

pub(crate) struct DesktopStream {
    frames: DesktopReceiver,
    input: DesktopInput,
}

enum DesktopInput {
    Local(NodeOwnerFence),
    Remote(mpsc::Sender<Vec<u8>>),
}

impl DesktopStream {
    pub(crate) async fn recv(&mut self) -> Result<Arc<Vec<u8>>, DesktopRelayEnd> {
        self.frames.recv().await
    }

    pub(crate) fn terminal(&self) -> DesktopTerminal {
        self.frames.terminal()
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> Result<Arc<Vec<u8>>, mpsc::error::TryRecvError> {
        self.frames.try_recv()
    }

    pub(crate) fn send_input(&self, dispatch: &NodeDispatch, data: Vec<u8>) -> AppResult<()> {
        if self.terminal().ended().is_some() {
            return Err(AppError::NodeOffline("Desktop relay unavailable".into()));
        }
        match &self.input {
            DesktopInput::Local(fence) => dispatch.manager.send_machine_frame(
                &fence.node_id,
                data,
                Some(&fence.connection_id),
            ),
            DesktopInput::Remote(sender) => sender
                .try_send(data)
                .map_err(|_| AppError::NodeOffline("Desktop relay unavailable".into())),
        }
    }
}

impl NodeDispatch {
    pub(crate) fn desktop_owner_disconnected(&self, ready: &ReadyDesktop) -> bool {
        let fence = ready.fence();
        fence.instance_name == self.identity.instance_name
            && fence.generation_id == self.identity.generation_id
            && !self.manager.is_connected(&fence.node_id)
    }

    async fn desktop_target_on(&self, ready: &ReadyDesktop) -> AppResult<OwnerTarget> {
        let node = crate::services::node_service::get_node_by_id(&self.db, &ready.fence().node_id)
            .await?
            .ok_or(AppError::MachineNotAllowed)?;
        match ready.revalidate(Some(&node)) {
            DesktopAdmission::Ready(_) => self.owner_target_snapshot(&node),
            DesktopAdmission::Offline
            | DesktopAdmission::Replaced
            | DesktopAdmission::Starting(_) => {
                Err(AppError::NodeOffline("Desktop connection changed".into()))
            }
            DesktopAdmission::Refused => Err(AppError::MachineCapabilityDisabled),
        }
    }

    pub(crate) async fn desktop_command_on(
        &self,
        ready: &ReadyDesktop,
        request: nyxid_machine::Request,
    ) -> AppResult<nyxid_machine::Response> {
        if request.node_id != ready.fence().node_id {
            return Err(AppError::MachineNotAllowed);
        }
        let target = self.desktop_target_on(ready).await?;
        self.machine_request_to_owner(request, target).await
    }

    /// Uses the signed owner-replica handshake for the admitted connection.
    pub(crate) async fn open_machine_desktop_on(
        &self,
        ready: &ReadyDesktop,
        session: &str,
    ) -> AppResult<DesktopStream> {
        let node = &ready.fence().node_id;
        match self.desktop_target_on(ready).await? {
            OwnerTarget::Local { fence } => Ok(DesktopStream {
                frames: self
                    .manager
                    .desktop_stream(node, session, Some(&fence.connection_id))?,
                input: DesktopInput::Local(fence),
            }),
            OwnerTarget::Remote { fence, base_url } => {
                let id = Uuid::parse_str(session).map_err(|_| AppError::MachineNotAllowed)?;
                self.open_remote_desktop(base_url, node, fence, id)
                    .await
                    .map_err(|error| error.error)
            }
        }
    }

    pub(super) async fn open_remote_desktop(
        &self,
        base_url: url::Url,
        node: &str,
        fence: NodeOwnerFence,
        id: Uuid,
    ) -> Result<DesktopStream, NodeProxyFailure> {
        let connection = self
            .connect_duplex_owner(
                base_url,
                node,
                DuplexOpen::MachineDesktop {
                    session_id: id.to_string(),
                },
                fence,
            )
            .await?;
        Ok(remote_stream(connection.socket, id, connection.ended))
    }
}

fn remote_stream(
    mut socket: OwnerSocket,
    id: Uuid,
    ended: Option<DesktopRelayEnd>,
) -> DesktopStream {
    let hub = DesktopRelayHub::new(id);
    let frames = hub.subscribe();
    let terminal = frames.terminal();
    let dropped = frames.dropped();
    let (sender, mut outgoing) = mpsc::channel::<Vec<u8>>(8);
    if let Some(end) = ended {
        hub.end(end);
        return DesktopStream {
            frames,
            input: DesktopInput::Remote(sender),
        };
    }
    crate::services::shutdown::process().spawn(async move {
        let work = async {
            loop {
                let event = tokio::select! {
                    frame = socket.next() => frame,
                    data = outgoing.recv() => {
                        let Some(data) = data else { return DesktopRelayEnd::UpstreamClosed };
                        if let Some(end) = terminal.ended() { return end; }
                        match timeout(WRITE_BUDGET, socket.send(TungsteniteMessage::Binary(data.into()))).await {
                            Ok(Ok(())) => continue,
                            Ok(Err(_)) => return DesktopRelayEnd::UpstreamClosed,
                            Err(_) => return DesktopRelayEnd::WriteTimeout,
                        }
                    }
                };
                match event {
                    Some(Ok(TungsteniteMessage::Binary(data))) => {
                        hub.publish(&data);
                        if let Some(end) = terminal.ended() { return end; }
                    }
                    Some(Ok(TungsteniteMessage::Text(text))) => {
                        let Ok(DuplexServerFrame::Closed { reason, .. }) = serde_json::from_str(&text) else {
                            return DesktopRelayEnd::InvalidFrame;
                        };
                        return DesktopRelayEnd::from_wire(reason.as_deref());
                    }
                    Some(Ok(TungsteniteMessage::Ping(_) | TungsteniteMessage::Pong(_))) => {
                        // Tungstenite schedules the Pong during the read.
                        match timeout(WRITE_BUDGET, socket.flush()).await {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => return DesktopRelayEnd::UpstreamClosed,
                            Err(_) => return DesktopRelayEnd::WriteTimeout,
                        }
                    }
                    _ => return DesktopRelayEnd::UpstreamClosed,
                }
            }
        };
        let end = tokio::select! {
            biased;
            end = terminal.clone().wait() => end,
            () = dropped.cancelled() => DesktopRelayEnd::UpstreamClosed,
            end = work => end,
        };
        hub.end(end);
        tracing::debug!(reason = end.code(), "Desktop owner relay ended");
        // The socket drops even when writes are stalled or its input queue is full.
    });
    DesktopStream {
        frames,
        input: DesktopInput::Remote(sender),
    }
}

pub(super) async fn serve(
    dispatch: Arc<NodeDispatch>,
    node_id: String,
    session_id: String,
    expected_connection_id: String,
    mut socket: WebSocket,
) {
    let Ok(id) = Uuid::parse_str(&session_id) else {
        return;
    };
    let mut receiver =
        match dispatch
            .manager
            .desktop_stream(&node_id, &session_id, Some(&expected_connection_id))
        {
            Ok(receiver) => receiver,
            Err(error) => {
                let failure = DuplexServerFrame::Failed {
                    failure: encode_wire_failure(&error, false),
                };
                let _ = timeout(WRITE_BUDGET, send_axum_json(&mut socket, &failure)).await;
                return;
            }
        };
    let terminal = receiver.terminal();
    let mut writer = DesktopWriter::default();
    let work = async {
        let opened = DuplexServerFrame::Opened {
            selected_protocol: None,
        };
        let Ok(json) = serde_json::to_string(&opened) else {
            return DesktopRelayEnd::InvalidFrame;
        };
        if let Err(end) = writer
            .send(socket.send(AxumWsMessage::Text(json.into())))
            .await
        {
            return end;
        }
        loop {
            tokio::select! {
                frame = receiver.recv() => {
                    let bytes = match frame {
                        Ok(bytes) => bytes,
                        Err(end) => return end,
                    };
                    if let Some(end) = terminal.ended() { return end; }
                    if let Err(end) = writer.send(socket.send(AxumWsMessage::Binary(bytes.as_ref().clone().into()))).await {
                        return end;
                    }
                }
                frame = socket.next() => match frame {
                    Some(Ok(AxumWsMessage::Binary(bytes))) => {
                        if let Some(end) = terminal.ended() { return end; }
                        let Ok(frame) = nyxid_machine::binary::Frame::decode(&bytes) else { return DesktopRelayEnd::InvalidFrame };
                        if frame.kind != nyxid_machine::binary::Kind::Input || frame.id != id || frame.end {
                            return DesktopRelayEnd::InvalidFrame;
                        }
                        if dispatch.manager.send_machine_frame(&node_id, bytes.to_vec(), Some(&expected_connection_id)).is_err() {
                            return DesktopRelayEnd::UpstreamClosed;
                        }
                    }
                    Some(Ok(AxumWsMessage::Ping(bytes))) => {
                        if let Err(end) = writer.send(socket.send(AxumWsMessage::Pong(bytes))).await {
                            return end;
                        }
                    }
                    Some(Ok(AxumWsMessage::Pong(_))) => {}
                    _ => return DesktopRelayEnd::UpstreamClosed,
                }
            }
        }
    };
    let end = tokio::select! {
        biased;
        end = terminal.clone().wait() => end,
        end = work => end,
    };
    tracing::debug!(reason = end.code(), "Desktop replica relay ended");
    if !writer.can_close() {
        return;
    }
    let _ = timeout(WRITE_BUDGET, async {
        let closed = DuplexServerFrame::Closed {
            code: Some(1008),
            reason: Some(end.code().into()),
            error: None,
        };
        if send_axum_json(&mut socket, &closed).await {
            let _ = socket.send(AxumWsMessage::Close(None)).await;
        }
    })
    .await;
}

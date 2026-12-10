use super::*;
use crate::services::machine_desktop_admission::{DesktopAdmission, ReadyDesktop};

pub(crate) struct DesktopStream {
    frames: mpsc::Receiver<Arc<Vec<u8>>>,
    input: DesktopInput,
}

enum DesktopInput {
    Local(NodeOwnerFence),
    Remote(mpsc::Sender<DuplexClientFrame>),
}

impl DesktopStream {
    pub(crate) async fn recv(&mut self) -> Option<Arc<Vec<u8>>> {
        self.frames.recv().await
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> Result<Arc<Vec<u8>>, mpsc::error::TryRecvError> {
        self.frames.try_recv()
    }

    pub(crate) fn send_input(&self, dispatch: &NodeDispatch, data: Vec<u8>) -> AppResult<()> {
        if self.frames.is_closed() {
            return Err(AppError::NodeOffline("Desktop relay unavailable".into()));
        }
        match &self.input {
            DesktopInput::Local(fence) => dispatch.manager.send_machine_frame(
                &fence.node_id,
                data,
                Some(&fence.connection_id),
            ),
            DesktopInput::Remote(sender) => sender
                .try_send(DuplexClientFrame::Data { data })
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
                let (sender, mut incoming, _) = self
                    .open_remote_duplex(
                        base_url,
                        node,
                        DuplexOpen::MachineDesktop {
                            session_id: session.into(),
                        },
                        fence,
                    )
                    .await
                    .map_err(|failure| failure.error)?;
                let closing = sender.clone();
                let (tx, frames) = mpsc::channel(2);
                crate::services::shutdown::process().spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            frame = incoming.recv() => match frame {
                                Some(DuplexServerFrame::Data { data }) => {
                                    let _ = tx.try_send(Arc::new(data));
                                }
                                _ => break,
                            }
                        }
                    }
                    let _ = closing.try_send(DuplexClientFrame::Close {
                        code: None,
                        reason: None,
                    });
                });
                Ok(DesktopStream {
                    frames,
                    input: DesktopInput::Remote(sender),
                })
            }
        }
    }
}

pub(super) async fn serve(
    dispatch: Arc<NodeDispatch>,
    node_id: String,
    session_id: String,
    expected_connection_id: String,
    mut socket: WebSocket,
) {
    if uuid::Uuid::parse_str(&session_id).is_err() {
        return;
    }
    let mut receiver =
        match dispatch
            .manager
            .desktop_stream(&node_id, &session_id, Some(&expected_connection_id))
        {
            Ok(receiver) => receiver,
            Err(error) => {
                let _ = send_axum_json(
                    &mut socket,
                    &DuplexServerFrame::Failed {
                        failure: encode_wire_failure(&error, false),
                    },
                )
                .await;
                return;
            }
        };
    if !send_axum_json(
        &mut socket,
        &DuplexServerFrame::Opened {
            selected_protocol: None,
        },
    )
    .await
    {
        return;
    }
    loop {
        tokio::select! {
            frame=receiver.recv()=>match frame {
                Some(bytes)=>if socket.send(AxumWsMessage::Binary(bytes.as_ref().clone().into())).await.is_err() {break;},
                None=>break,
            },
            frame=socket.next()=>match frame {
                Some(Ok(AxumWsMessage::Binary(bytes)))=>{
                    let Ok(frame)=nyxid_machine::binary::Frame::decode(&bytes) else {break;};
                    if frame.kind != nyxid_machine::binary::Kind::Input || frame.id.to_string()!=session_id {break;}
                    if dispatch.manager.send_machine_frame(&node_id,bytes.to_vec(),Some(&expected_connection_id)).is_err(){break;}
                },
                Some(Ok(AxumWsMessage::Ping(_)))=>{},
                _=>break,
            }
        }
    }
}

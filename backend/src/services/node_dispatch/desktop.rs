use super::*;

impl NodeDispatch {
    /// Uses the same signed, fenced owner-replica handshake as browser SSH.
    pub async fn open_machine_desktop(
        &self,
        node: &str,
        session: &str,
        viewer: &str,
    ) -> AppResult<mpsc::Receiver<Arc<Vec<u8>>>> {
        match self.owner_target(node).await? {
            OwnerTarget::Local { fence } => {
                self.manager
                    .desktop_stream(node, session, Some(&fence.connection_id))
            }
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
                let key = duplex_key("desktop", node, viewer);
                self.remote_duplex.insert(key.clone(), sender.clone());
                let sessions = self.remote_duplex.clone();
                let (tx, rx) = mpsc::channel(2);
                crate::services::shutdown::process().spawn(async move {
                    loop {
                        tokio::select! {
                            _=tx.closed()=>break,
                            frame=incoming.recv()=>match frame {
                                Some(DuplexServerFrame::Data{data})=>{let _=tx.try_send(Arc::new(data));},
                                _=>break,
                            }
                        }
                    }
                    sessions.remove(&key);
                    let _ = sender.try_send(DuplexClientFrame::Close {
                        code: None,
                        reason: None,
                    });
                });
                Ok(rx)
            }
        }
    }

    pub fn machine_desktop_input(&self, node: &str, viewer: &str, data: Vec<u8>) -> AppResult<()> {
        if let Some(sender) = self.remote_duplex.get(&duplex_key("desktop", node, viewer)) {
            sender
                .try_send(DuplexClientFrame::Data { data })
                .map_err(|_| AppError::NodeOffline("Desktop relay unavailable".into()))
        } else {
            self.manager.send_machine_frame(node, data, None)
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
    let Ok(mut receiver) =
        dispatch
            .manager
            .desktop_stream(&node_id, &session_id, Some(&expected_connection_id))
    else {
        return;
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

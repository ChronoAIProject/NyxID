use super::*;
use crate::services::machine_desktop_relay::{DesktopRelayEnd, WRITE_BUDGET};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig},
};

pub(super) type OwnerSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(super) struct OwnerConnection {
    pub(super) socket: OwnerSocket,
    pub(super) selected_protocol: Option<String>,
    pub(super) ended: Option<DesktopRelayEnd>,
}

impl NodeDispatch {
    pub(super) async fn connect_duplex_owner(
        &self,
        base_url: url::Url,
        node_id: &str,
        operation: DuplexOpen,
        fence: NodeOwnerFence,
    ) -> Result<OwnerConnection, NodeProxyFailure> {
        let machine_desktop = matches!(&operation, DuplexOpen::MachineDesktop { .. });
        let path = internal_path(node_id, "duplex");
        let body = to_secret_string(&DuplexEnvelope { fence, operation }).map_err(|error| {
            AppError::Internal(format!("Failed to encode node duplex request: {error}"))
        })?;
        let body = Bytes::from_owner(body);
        let mut url = join_internal_url(&base_url, &path)?;
        url.set_scheme(if base_url.scheme() == "https" {
            "wss"
        } else {
            "ws"
        })
        .map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".to_string()))?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".to_string()))?;
        request
            .headers_mut()
            .extend(self.auth.signed_headers("GET", &path, &body));
        let websocket_config = WebSocketConfig::default()
            .max_message_size(Some(self.internal_message_limit))
            .max_frame_size(Some(self.internal_message_limit));
        let (mut socket, _) =
            tokio_tungstenite::connect_async_with_config(request, Some(websocket_config), false)
                .await
                .map_err(|_| {
                    NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                        "Node owner replica is unavailable".into(),
                    ))
                })?;
        let send = socket.send(TungsteniteMessage::Text(
            body.try_into().expect("serialized JSON is UTF-8"),
        ));
        let result = if machine_desktop {
            tokio::time::timeout(WRITE_BUDGET, send)
                .await
                .map_err(|_| AppError::NodeProxyTimeout)?
        } else {
            send.await
        };
        result.map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".into()))?;
        let first = tokio::time::timeout(self.duplex_handshake_timeout, socket.next())
            .await
            .ok()
            .flatten()
            .and_then(Result::ok)
            .and_then(tungstenite_json)
            .ok_or_else(|| {
                AppError::NodeOffline("Node owner replica rejected session".to_string())
            })?;
        let (selected_protocol, ended) = match first {
            DuplexServerFrame::Opened { selected_protocol } => (selected_protocol, None),
            DuplexServerFrame::Closed { reason, .. } if machine_desktop => {
                (None, Some(DesktopRelayEnd::from_wire(reason.as_deref())))
            }
            DuplexServerFrame::Failed { failure } if !failure.dispatched => {
                return Err(NodeProxyFailure::before_dispatch(decode_wire_failure(
                    failure,
                )));
            }
            DuplexServerFrame::Failed { failure } => {
                return Err(NodeProxyFailure::after_dispatch(decode_wire_failure(
                    failure,
                )));
            }
            _ => {
                return Err(AppError::NodeOffline(
                    "Invalid response from node owner replica".to_string(),
                )
                .into());
            }
        };
        Ok(OwnerConnection {
            socket,
            selected_protocol,
            ended,
        })
    }
}

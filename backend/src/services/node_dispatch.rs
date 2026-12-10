use crate::crypto::secret_json::to_secret_string;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message as AxumWsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::errors::{AppError, AppResult};
use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeConnectionOwner};
use crate::services::billing::route_inventory::BillingEgressPermit;
use crate::services::internal_auth::InternalAuth;
use crate::services::node_owner_service::{NodeOwnerFence, ReplicaIdentity};
use crate::services::node_ws_manager::{
    CredentialUpdateParams, CredentialVersion, NodeProxyFailure, NodeProxyRequest,
    NodeProxyResponse, NodeRequestSignature, NodeSshExecRequest, NodeSshExecResult,
    NodeSshNodeKeyExecRequest, NodeSshTunnelRequest, NodeWebTerminalRequest, NodeWsManager,
    NodeWsProxyRequest, NodeWsProxySession, PendingCredentialCiphertextParams, ProxyResponseType,
    SshTunnelChunk, StreamChunk, WebTerminalChunk, WsProxyFrame, base64_bytes, sign_proxy_request,
    sign_ssh_exec_request, sign_ssh_node_exec_request, sign_ssh_tunnel_request,
    sign_web_terminal_request, sign_ws_proxy_request,
};
use tokio_tungstenite::tungstenite::Message as TungsteniteMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const INTERNAL_PROXY_KIND: &str = "x-nyxid-proxy-kind";
const INTERNAL_PROXY_STATUS: &str = "x-nyxid-proxy-status";
const INTERNAL_PROXY_HEADERS: &str = "x-nyxid-proxy-headers";
const INTERNAL_DISPATCHED: &str = "x-nyxid-dispatched";
const INTERNAL_PATH_PREFIX: &str = "/internal/v1/nodes";

const FENCE_REFUSED: &str = "x-nyxid-fence-refused";
pub(crate) const HANDOVER_WAIT: Duration = Duration::from_secs(4);

#[cfg(test)]
tokio::task_local! {
    pub(crate) static WAITING_FOR_NODE_HANDOVER: Arc<tokio::sync::Notify>;
}

#[derive(Clone, Debug)]
pub(crate) struct NodeHandover {
    previous: Option<String>,
}

impl NodeHandover {
    fn for_failure(mut failure: NodeProxyFailure, previous: Option<String>) -> NodeProxyFailure {
        if !failure.dispatched && matches!(failure.error, AppError::NodeOffline(_)) {
            failure.handover = Some(Self { previous });
        }
        failure
    }

    pub(crate) async fn wait_recent_release(
        db: &mongodb::Database,
        manager: &NodeWsManager,
        node_id: &str,
    ) -> bool {
        let recent =
            chrono::Utc::now() - chrono::TimeDelta::seconds(HANDOVER_WAIT.as_secs() as i64);
        tokio::time::timeout(HANDOVER_WAIT, async {
            let filter = mongodb::bson::doc! {
                "_id": node_id, "is_active": true,
                "$or": [
                    {"handover_released_at": {"$gt": mongodb::bson::DateTime::from_chrono(recent)}},
                    {"connection_owner.claimed_at": {"$gt": mongodb::bson::DateTime::from_chrono(recent)}},
                ]
            };
            if !db.collection::<Node>(NODES).find_one(filter).await.is_ok_and(|node| node.is_some()) {
                return false;
            }
            Self { previous: None }.wait(db, manager, node_id).await
        }).await.unwrap_or(false)
    }

    /// Only a failed operation pays for polling. A live legacy lease cannot
    /// be stolen after a crash, so stop at the first unchanged legacy fence.
    pub(crate) async fn wait(
        &self,
        db: &mongodb::Database,
        manager: &NodeWsManager,
        node_id: &str,
    ) -> bool {
        tokio::time::timeout(HANDOVER_WAIT, async {
            loop {
                let Ok(Some(node)) = db
                    .collection::<Node>(NODES)
                    .find_one(mongodb::bson::doc! {"_id": node_id})
                    .await
                else {
                    return false;
                };
                if !node.is_active {
                    return false;
                }
                let now = chrono::Utc::now();
                match crate::services::node_owner_service::live_owner(&node, now) {
                    Some(owner)
                        if Some(owner.connection_id.as_str()) != self.previous.as_deref() =>
                    {
                        if owner.capabilities_resolved
                            || manager.has_connection(node_id, &owner.connection_id)
                        {
                            return true;
                        }
                    }
                    Some(owner)
                        if owner.retirement_hash_v1.is_none() && !owner.handover_pending =>
                    {
                        return false;
                    }
                    None if node.connected_at.is_none()
                        || node.updated_at
                            < now - chrono::TimeDelta::seconds(HANDOVER_WAIT.as_secs() as i64) =>
                    {
                        return false;
                    }
                    _ => {}
                }
                #[cfg(test)]
                let _ = WAITING_FOR_NODE_HANDOVER.try_with(|waiting| waiting.notify_one());
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .unwrap_or(false)
    }
}

fn transport_failure(error: reqwest::Error) -> NodeProxyFailure {
    // This client has neither redirects nor automatic retries. is_connect()
    // describes connection establishment on the single hop to the owner.
    let before = error.is_connect();
    let public = AppError::NodeOffline("Node owner replica is unavailable".into());
    if before {
        NodeProxyFailure::before_dispatch(public)
    } else {
        NodeProxyFailure::after_dispatch(public)
    }
}

impl From<AppError> for NodeProxyFailure {
    fn from(error: AppError) -> Self {
        Self::after_dispatch(error)
    }
}

async fn decode_control_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
) -> Result<T, NodeProxyFailure> {
    if response.status() == StatusCode::CONFLICT
        && response
            .headers()
            .get(FENCE_REFUSED)
            .is_some_and(|v| v == "true")
    {
        return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
            "Node owner replica rejected the request".into(),
        )));
    }
    decode_json_response(response)
        .await
        .map_err(NodeProxyFailure::after_dispatch)
}

fn fence_refusal() -> Response {
    (StatusCode::CONFLICT, [(FENCE_REFUSED, "true")]).into_response()
}

#[derive(Clone)]
pub struct NodeDispatch {
    db: mongodb::Database,
    manager: Arc<NodeWsManager>,
    identity: Arc<ReplicaIdentity>,
    http_client: reqwest::Client,
    auth: InternalAuth,
    internal_message_limit: usize,
    duplex_handshake_timeout: Duration,
    remote_duplex: Arc<DashMap<String, mpsc::Sender<DuplexClientFrame>>>,
}

impl NodeDispatch {
    pub fn new(
        db: mongodb::Database,
        manager: Arc<NodeWsManager>,
        identity: Arc<ReplicaIdentity>,
        auth: InternalAuth,
        internal_message_limit: usize,
        duplex_handshake_timeout: Duration,
    ) -> Self {
        Self {
            db,
            manager,
            identity,
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .no_proxy()
                // Allow Linux to retransmit a lost SYN after its initial one-second timeout.
                .connect_timeout(Duration::from_secs(2))
                .build()
                .expect("internal node HTTP client"),
            auth,
            internal_message_limit,
            duplex_handshake_timeout,
            remote_duplex: Arc::new(DashMap::new()),
        }
    }

    pub fn local_manager(&self) -> &Arc<NodeWsManager> {
        &self.manager
    }

    /// A failed relay hop is ambiguous until the node's connection ownership is checked.
    pub(crate) async fn confirms_node_offline(&self, node_id: &str) -> bool {
        let Ok(Some(node)) = self
            .db
            .collection::<Node>(NODES)
            .find_one(mongodb::bson::doc! { "_id": node_id })
            .await
        else {
            return false;
        };
        if !node.is_active {
            return false;
        }
        match crate::services::node_owner_service::live_owner(&node, chrono::Utc::now()) {
            None => !self.manager.is_connected(node_id),
            Some(owner) => matches!(
                route_for_owner(&self.identity, owner, self.manager.is_connected(node_id),),
                OwnerRoute::Unavailable
            ),
        }
    }

    pub async fn session_info(
        &self,
        node_id: &str,
    ) -> crate::services::node_ws_manager::NodeSessionInfo {
        let Ok(Some(node)) = self
            .db
            .collection::<Node>(NODES)
            .find_one(mongodb::bson::doc! { "_id": node_id })
            .await
        else {
            return crate::services::node_ws_manager::NodeSessionInfo::disconnected();
        };
        let Some(owner) =
            crate::services::node_owner_service::live_owner(&node, chrono::Utc::now())
        else {
            return crate::services::node_ws_manager::NodeSessionInfo::disconnected();
        };
        if owner.instance_name == self.identity.instance_name
            && owner.generation_id == self.identity.generation_id
            && self.manager.has_connection(node_id, &owner.connection_id)
        {
            return self.manager.session_info(node_id);
        }
        crate::services::node_ws_manager::NodeSessionInfo {
            is_connected: true,
            capabilities_resolved: owner.capabilities_resolved,
            capabilities: crate::services::node_ws_manager::NodeCapabilitiesFlags {
                http_signature_v2: owner.http_signature_v2,
                proxy_upload_v1: owner.proxy_upload_v1,
                http_cancellation: owner.http_cancellation,
                credential_ack_correlation: owner.credential_ack_correlation,
                credential_target_update_v1: owner.credential_target_update_v1,
                remote_credential_crypto_v1: owner.remote_credential_crypto_v1,
                machine_execution_approval_v1: owner.machine_execution_approval_v1,
                proxy_max_body_size: owner.proxy_max_body_size,
            },
        }
    }

    pub async fn await_capability_resolution(&self, node_id: &str, timeout: Duration) {
        let started = tokio::time::Instant::now();
        loop {
            let info = self.session_info(node_id).await;
            if !info.is_connected || info.capabilities_resolved || started.elapsed() >= timeout {
                return;
            }
            tokio::time::sleep(
                Duration::from_millis(25).min(timeout.saturating_sub(started.elapsed())),
            )
            .await;
        }
    }

    /// For control operations whose caller has selected a single node. A
    /// refused open can move to another fence; established sessions never do.
    async fn with_owner<T, F>(
        &self,
        node_id: &str,
        send: impl Fn(OwnerTarget) -> F + Send + Sync,
    ) -> Result<T, NodeProxyFailure>
    where
        F: std::future::Future<Output = Result<T, NodeProxyFailure>> + Send,
    {
        let first = self.owner_target(node_id).await;
        let previous = first
            .as_ref()
            .ok()
            .map(|target| target.fence().connection_id.clone());
        let result = match first {
            Ok(target) => send(target).await,
            Err(error) => Err(NodeProxyFailure::before_dispatch(error)),
        };
        match result {
            Err(failure)
                if !failure.dispatched
                    && matches!(failure.error, AppError::NodeOffline(_))
                    && (NodeHandover { previous })
                        .wait(&self.db, &self.manager, node_id)
                        .await =>
            {
                send(
                    self.owner_target(node_id)
                        .await
                        .map_err(NodeProxyFailure::before_dispatch)?,
                )
                .await
            }
            other => other,
        }
    }

    async fn owner_target(&self, node_id: &str) -> AppResult<OwnerTarget> {
        let node = self
            .db
            .collection::<Node>(NODES)
            .find_one(mongodb::bson::doc! { "_id": node_id })
            .await?
            .ok_or_else(|| AppError::NodeNotFound("Node not found".to_string()))?;
        self.owner_target_snapshot(&node)
    }

    fn owner_target_snapshot(&self, node: &Node) -> AppResult<OwnerTarget> {
        let node_id = node.id.as_str();
        let owner = crate::services::node_owner_service::live_owner(node, chrono::Utc::now())
            .cloned()
            .ok_or_else(|| AppError::NodeOffline("Node is not connected".to_string()))?;
        let fence = NodeOwnerFence::from_owner(node_id, &owner);
        match route_for_owner(
            &self.identity,
            &owner,
            self.manager.has_connection(node_id, &owner.connection_id),
        ) {
            OwnerRoute::Local => Ok(OwnerTarget::Local { fence }),
            OwnerRoute::Remote => Ok(OwnerTarget::Remote {
                fence,
                base_url: validated_owner_url(&owner.internal_base_url)?,
            }),
            OwnerRoute::Unavailable => {
                Err(AppError::NodeOffline("Node is not connected".to_string()))
            }
        }
    }

    pub(crate) async fn send_proxy_request_classified(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        self.send_proxy_request_classified_guarded(node_id, request, signing_secret, permit, None)
            .await
    }

    pub(crate) async fn send_proxy_request_classified_guarded(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
        guard: Option<&super::assistant_service_execution::HttpEgressGuard<'_>>,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        let signature = signing_secret.map(|secret| sign_proxy_request(secret, &request));
        let target = self.owner_target(node_id).await.map_err(|error| {
            NodeHandover::for_failure(NodeProxyFailure::before_dispatch(error), None)
        })?;
        let previous = target.fence().connection_id.clone();
        match target {
            OwnerTarget::Local { fence } => {
                self.manager
                    .send_proxy_request_classified_prepared_guarded(
                        node_id,
                        request,
                        signature,
                        Some(&fence.connection_id),
                        permit,
                        guard,
                    )
                    .await
            }
            OwnerTarget::Remote { fence, base_url } => {
                self.remote_proxy(base_url, fence, request, signature, guard)
                    .await
            }
        }
        .map_err(|failure| NodeHandover::for_failure(failure, Some(previous)))
    }

    async fn remote_proxy(
        &self,
        base_url: url::Url,
        fence: NodeOwnerFence,
        request: NodeProxyRequest,
        signature: Option<NodeRequestSignature>,
        guard: Option<&super::assistant_service_execution::HttpEgressGuard<'_>>,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        if request.target_id.is_some() {
            self.await_capability_resolution(&fence.node_id, Duration::from_millis(500))
                .await;
            if signature.is_none()
                || !self
                    .session_info(&fence.node_id)
                    .await
                    .capabilities
                    .http_signature_v2
            {
                return Err(NodeProxyFailure::before_dispatch(
                    AppError::NodeHttpSignatureUnsupported,
                ));
            }
        }
        let node_id = fence.node_id.clone();
        let request_id = request.request_id.clone();
        let path = internal_path(&node_id, "proxy");
        let body = to_secret_string(&ProxyEnvelope {
            fence: fence.clone(),
            request,
            signature,
        })
        .map_err(|error| {
            NodeProxyFailure::before_dispatch(AppError::Internal(format!(
                "Failed to encode internal node proxy request: {error}"
            )))
        })?;
        let body = Bytes::from_owner(body);
        let headers = self.auth.signed_headers("POST", &path, &body);
        let url = join_internal_url(&base_url, &path).map_err(NodeProxyFailure::before_dispatch)?;
        let cancel_path = internal_path(&node_id, "proxy-cancel");
        let cancel_body = serde_json::to_vec(&CancelEnvelope {
            fence,
            request_id: request_id.clone(),
        })
        .map_err(|error| {
            NodeProxyFailure::before_dispatch(AppError::Internal(format!(
                "Failed to encode internal node cancellation: {error}"
            )))
        })?;
        let cancel_url = join_internal_url(&base_url, &cancel_path)
            .map_err(NodeProxyFailure::before_dispatch)?;
        let request = self
            .http_client
            .post(url)
            .headers(headers)
            .body(body)
            .build()
            .map_err(|error| {
                NodeProxyFailure::before_dispatch(AppError::Internal(error.to_string()))
            })?;
        if let Some(guard) = guard {
            guard
                .begin_zoho_lark_dispatch()
                .await
                .map_err(NodeProxyFailure::before_dispatch)?;
        }
        let mut cancellation = RemoteProxyCancellationGuard {
            request: Some(
                self.http_client
                    .post(cancel_url)
                    .headers(self.auth.signed_headers("POST", &cancel_path, &cancel_body))
                    .body(cancel_body),
            ),
        };
        let response = self
            .http_client
            .execute(request)
            .await
            .map_err(transport_failure)?;
        cancellation.disarm();
        if !response.status().is_success() {
            return Err(decode_proxy_failure(response).await);
        }
        Self::decode_proxy_response(response, request_id).await
    }

    async fn decode_proxy_response(
        response: reqwest::Response,
        request_id: String,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        let kind = response
            .headers()
            .get(INTERNAL_PROXY_KIND)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let status = response
            .headers()
            .get(INTERNAL_PROXY_STATUS)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u16>().ok())
            .ok_or_else(|| {
                NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                    "Invalid response from node owner replica".to_string(),
                ))
            })?;
        let response_headers =
            decode_proxy_headers(response.headers()).map_err(NodeProxyFailure::after_dispatch)?;
        if kind == "complete" {
            let bytes = response.bytes().await.map_err(|_| {
                NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                    "Node owner replica response ended unexpectedly".to_string(),
                ))
            })?;
            return Ok(ProxyResponseType::Complete(NodeProxyResponse {
                request_id,
                status,
                headers: response_headers,
                body: bytes.to_vec(),
            }));
        }
        if kind != "streaming" {
            return Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                "Invalid response from node owner replica".to_string(),
            )));
        }
        let (tx, rx) = mpsc::channel(1024);
        tx.try_send(StreamChunk::Start {
            status,
            headers: response_headers,
        })
        .map_err(|_| {
            NodeProxyFailure::after_dispatch(AppError::Internal(
                "Failed to initialize internal node stream".to_string(),
            ))
        })?;
        crate::services::shutdown::process().spawn(async move {
            let mut stream = response.bytes_stream();
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    item = stream.next() => match item {
                        Some(Ok(bytes)) => {
                            if tx.send(StreamChunk::Data(bytes.to_vec())).await.is_err() {
                                break;
                            }
                        }
                        Some(Err(_)) => {
                            let _ = tx.send(StreamChunk::Error(
                                "Node owner replica stream failed".to_string(),
                            )).await;
                            break;
                        }
                        None => {
                            let _ = tx.send(StreamChunk::End).await;
                            break;
                        }
                    }
                }
            }
        });
        Ok(ProxyResponseType::Streaming(rx.into()))
    }

    pub(crate) async fn proxy_upload(
        &self,
        request: nyxid_machine::Request<nyxid_service_adapters::secret_json::WireJson>,
        body: Body,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        let node_id = request.node_id.clone();
        let request_id = request.request_id.clone();
        match self
            .owner_target(&node_id)
            .await
            .map_err(NodeProxyFailure::before_dispatch)?
        {
            OwnerTarget::Local { fence } => {
                self.manager
                    .proxy_upload(request, body, Some(&fence.connection_id))
                    .await
            }
            OwnerTarget::Remote { fence, base_url } => {
                let path = internal_path(&node_id, "proxy-upload");
                let envelope =
                    to_secret_string(&MachineEnvelope { fence, request }).map_err(|_| {
                        NodeProxyFailure::before_dispatch(AppError::Internal(
                            "Upload envelope encoding failed".into(),
                        ))
                    })?;
                let encoded = zeroize::Zeroizing::new(
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(envelope.as_bytes()),
                );
                let mut header = HeaderValue::from_str(&encoded).expect("base64 header");
                header.set_sensitive(true);
                let url = join_internal_url(&base_url, &path)
                    .map_err(NodeProxyFailure::before_dispatch)?;
                let response = self
                    .http_client
                    .post(url)
                    .headers(self.auth.signed_headers("POST", &path, envelope.as_bytes()))
                    .header("x-nyxid-upload-open", header)
                    .body(reqwest::Body::wrap_stream(body.into_data_stream()))
                    .send()
                    .await
                    .map_err(transport_failure)?;
                if !response.status().is_success() {
                    return Err(decode_proxy_failure(response).await);
                }
                Self::decode_proxy_response(response, request_id).await
            }
        }
    }

    pub async fn machine_request(
        &self,
        request: nyxid_machine::Request,
    ) -> AppResult<nyxid_machine::Response> {
        let node_id = request.node_id.clone();
        let target = self.owner_target(&node_id).await?;
        self.machine_request_to_owner(request, target).await
    }

    /// Reuse the live node snapshot loaded by this machine tool call. The
    /// connection fence is still checked at dispatch on the owning replica.
    pub(crate) async fn machine_request_with_node(
        &self,
        request: nyxid_machine::Request,
        node: &Node,
    ) -> AppResult<nyxid_machine::Response> {
        if request.node_id != node.id {
            return Err(AppError::MachineNotAllowed);
        }
        self.machine_request_to_owner(request, self.owner_target_snapshot(node)?)
            .await
    }

    async fn machine_request_to_owner(
        &self,
        request: nyxid_machine::Request,
        target: OwnerTarget,
    ) -> AppResult<nyxid_machine::Response> {
        let node_id = request.node_id.clone();
        match target {
            OwnerTarget::Local { fence } => {
                self.manager
                    .machine_request(request, Some(&fence.connection_id))
                    .await
            }
            OwnerTarget::Remote { fence, base_url } => {
                let path = internal_path(&node_id, "machine");
                let body = serde_json::to_vec(&MachineEnvelope { fence, request })
                    .map_err(|_| AppError::Internal("Machine request encoding failed".into()))?;
                let response = self
                    .http_client
                    .post(join_internal_url(&base_url, &path)?)
                    .headers(self.auth.signed_headers("POST", &path, &body))
                    .body(body)
                    .send()
                    .await
                    .map_err(|_| {
                        AppError::NodeOffline("Machine owner replica unavailable".into())
                    })?;
                decode_json_response(response).await
            }
        }
    }

    pub(crate) async fn exec_ssh_command(
        &self,
        node_id: &str,
        request: NodeSshExecRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
    ) -> Result<NodeSshExecResult, NodeProxyFailure> {
        let signature = signing_secret.map(|secret| sign_ssh_exec_request(secret, &request));
        self.exec_prepared(node_id, ExecRequest::Cert { request, signature }, permit)
            .await
    }

    pub(crate) async fn open_ssh_tunnel(
        &self,
        node_id: &str,
        request: NodeSshTunnelRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
    ) -> AppResult<mpsc::Receiver<SshTunnelChunk>> {
        let signature = signing_secret.map(|secret| sign_ssh_tunnel_request(secret, &request));
        self.with_owner(node_id, |target| {
            let request = request.clone();
            let signature = signature.clone();
            async move {
                match target {
                    OwnerTarget::Local { fence } => {
                        self.manager
                            .open_ssh_tunnel_prepared(
                                node_id,
                                request,
                                signature,
                                Some(&fence.connection_id),
                                permit,
                            )
                            .await
                    }
                    OwnerTarget::Remote { fence, base_url } => {
                        let session_id = request.session_id.clone();
                        let (sender, mut incoming, _) = self
                            .open_remote_duplex(
                                base_url,
                                node_id,
                                DuplexOpen::SshTunnel { request, signature },
                                fence,
                            )
                            .await?;
                        let key = duplex_key("ssh", node_id, &session_id);
                        self.remote_duplex.insert(key.clone(), sender.clone());
                        let (tx, rx) = mpsc::channel(256);
                        let sessions = self.remote_duplex.clone();
                        crate::services::shutdown::process().spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            event = incoming.recv() => match event {
                                Some(DuplexServerFrame::Data { data }) => {
                                    if tx.send(SshTunnelChunk::Data(data)).await.is_err() { break; }
                                }
                                Some(DuplexServerFrame::Closed { error, .. }) => {
                                    let _ = tx.send(SshTunnelChunk::Closed(error)).await;
                                    break;
                                }
                                Some(DuplexServerFrame::Failed { failure }) => {
                                    let _ = tx.send(SshTunnelChunk::Closed(Some(
                                        decode_wire_failure(failure).to_string(),
                                    ))).await;
                                    break;
                                }
                                Some(_) => {}
                                None => {
                                    let _ = tx.send(SshTunnelChunk::Closed(Some(
                                        "Node owner replica session closed".to_string(),
                                    ))).await;
                                    break;
                                }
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
        })
        .await
        .map_err(|failure| failure.error)
    }

    pub fn send_ssh_tunnel_data(
        &self,
        node_id: &str,
        session_id: &str,
        data: &[u8],
    ) -> AppResult<()> {
        if let Some(sender) = self
            .remote_duplex
            .get(&duplex_key("ssh", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Data {
                    data: data.to_vec(),
                })
                .map_err(|_| AppError::NodeOffline("Node tunnel is unavailable".to_string()));
        }
        self.manager.send_ssh_tunnel_data(node_id, session_id, data)
    }

    pub fn close_ssh_tunnel(&self, node_id: &str, session_id: &str) -> AppResult<()> {
        if let Some((_, sender)) = self
            .remote_duplex
            .remove(&duplex_key("ssh", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Close {
                    code: None,
                    reason: None,
                })
                .map_err(|_| AppError::NodeOffline("Node tunnel is unavailable".to_string()));
        }
        self.manager.close_ssh_tunnel(node_id, session_id)
    }

    pub(crate) async fn open_web_terminal(
        &self,
        node_id: &str,
        request: NodeWebTerminalRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
    ) -> AppResult<mpsc::Receiver<WebTerminalChunk>> {
        let signature = signing_secret.map(|secret| sign_web_terminal_request(secret, &request));
        self.with_owner(node_id, |target| {
            let request = request.clone();
            let signature = signature.clone();
            async move { match target {
            OwnerTarget::Local { fence } => {
                self.manager
                    .open_web_terminal_prepared(
                        node_id,
                        request,
                        signature,
                        Some(&fence.connection_id),
                        permit,
                    )
                    .await
            }
            OwnerTarget::Remote { fence, base_url } => {
                let session_id = request.session_id.clone();
                let (sender, mut incoming, _) = self
                    .open_remote_duplex(
                        base_url,
                        node_id,
                        DuplexOpen::WebTerminal { request, signature },
                        fence,
                    )
                    .await?;
                let key = duplex_key("terminal", node_id, &session_id);
                self.remote_duplex.insert(key.clone(), sender.clone());
                let (tx, rx) = mpsc::channel(256);
                let sessions = self.remote_duplex.clone();
                crate::services::shutdown::process().spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            event = incoming.recv() => match event {
                                Some(DuplexServerFrame::Data { data }) => {
                                    if tx.send(WebTerminalChunk::Data(data)).await.is_err() { break; }
                                }
                                Some(DuplexServerFrame::Closed { error, .. }) => {
                                    let _ = tx.send(WebTerminalChunk::Closed(error)).await;
                                    break;
                                }
                                Some(DuplexServerFrame::Failed { failure }) => {
                                    let _ = tx.send(WebTerminalChunk::Closed(Some(
                                        decode_wire_failure(failure).to_string(),
                                    ))).await;
                                    break;
                                }
                                Some(_) => {}
                                None => {
                                    let _ = tx.send(WebTerminalChunk::Closed(Some(
                                        "Node owner replica session closed".to_string(),
                                    ))).await;
                                    break;
                                }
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
        }}).await.map_err(|failure| failure.error)
    }

    pub fn send_web_terminal_data(
        &self,
        node_id: &str,
        session_id: &str,
        data: &[u8],
    ) -> AppResult<()> {
        if let Some(sender) = self
            .remote_duplex
            .get(&duplex_key("terminal", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Data {
                    data: data.to_vec(),
                })
                .map_err(|_| AppError::NodeOffline("Node terminal is unavailable".to_string()));
        }
        self.manager
            .send_web_terminal_data(node_id, session_id, data)
    }

    pub fn send_web_terminal_resize(
        &self,
        node_id: &str,
        session_id: &str,
        cols: u32,
        rows: u32,
    ) -> AppResult<()> {
        if let Some(sender) = self
            .remote_duplex
            .get(&duplex_key("terminal", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Resize { cols, rows })
                .map_err(|_| AppError::NodeOffline("Node terminal is unavailable".to_string()));
        }
        self.manager
            .send_web_terminal_resize(node_id, session_id, cols, rows)
    }

    pub fn close_web_terminal(&self, node_id: &str, session_id: &str) -> AppResult<()> {
        if let Some((_, sender)) = self
            .remote_duplex
            .remove(&duplex_key("terminal", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Close {
                    code: None,
                    reason: None,
                })
                .map_err(|_| AppError::NodeOffline("Node terminal is unavailable".to_string()));
        }
        self.manager.close_web_terminal(node_id, session_id)
    }

    pub(crate) async fn open_ws_proxy(
        &self,
        node_id: &str,
        request: NodeWsProxyRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
    ) -> AppResult<NodeWsProxySession> {
        let signature = signing_secret.map(|secret| sign_ws_proxy_request(secret, &request));
        self.with_owner(node_id, |target| {
            let request = request.clone();
            let signature = signature.clone();
            async move { match target {
            OwnerTarget::Local { fence } => {
                self.manager
                    .open_ws_proxy_prepared(
                        node_id,
                        request,
                        signature,
                        Some(&fence.connection_id),
                        permit,
                    )
                    .await
            }
            OwnerTarget::Remote { fence, base_url } => {
                let session_id = request.session_id.clone();
                let (sender, mut incoming, selected_protocol) = self
                    .open_remote_duplex(
                        base_url,
                        node_id,
                        DuplexOpen::WsProxy { request, signature },
                        fence,
                    )
                    .await?;
                let key = duplex_key("ws", node_id, &session_id);
                self.remote_duplex.insert(key.clone(), sender.clone());
                let (tx, rx) = mpsc::channel(512);
                let sessions = self.remote_duplex.clone();
                crate::services::shutdown::process().spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tx.closed() => break,
                            event = incoming.recv() => match event {
                                Some(DuplexServerFrame::Text { data }) => {
                                    if tx.send(WsProxyFrame::Text(data)).await.is_err() { break; }
                                }
                                Some(DuplexServerFrame::Data { data }) => {
                                    if tx.send(WsProxyFrame::Binary(data)).await.is_err() { break; }
                                }
                                Some(DuplexServerFrame::Injected { trigger_kind, frame_index }) => {
                                    if tx.send(WsProxyFrame::Injected { trigger_kind, frame_index }).await.is_err() { break; }
                                }
                                Some(DuplexServerFrame::Closed { code, reason, error }) => {
                                    let frame = if let Some(message) = error {
                                        WsProxyFrame::Error(message)
                                    } else {
                                        WsProxyFrame::Closed { code, reason }
                                    };
                                    let _ = tx.send(frame).await;
                                    break;
                                }
                                Some(DuplexServerFrame::Failed { failure }) => {
                                    let _ = tx.send(WsProxyFrame::Error(
                                        decode_wire_failure(failure).to_string(),
                                    )).await;
                                    break;
                                }
                                Some(_) => {}
                                None => {
                                    let _ = tx.send(WsProxyFrame::Error(
                                        "Node owner replica session closed".to_string(),
                                    )).await;
                                    break;
                                }
                            }
                        }
                    }
                    sessions.remove(&key);
                    let _ = sender.try_send(DuplexClientFrame::Close {
                        code: None,
                        reason: None,
                    });
                });
                Ok(NodeWsProxySession {
                    frames: rx,
                    selected_protocol,
                })
            }
        }
        }}).await.map_err(|failure| failure.error)
    }

    pub fn send_ws_proxy_text(&self, node_id: &str, session_id: &str, data: &str) -> AppResult<()> {
        if let Some(sender) = self
            .remote_duplex
            .get(&duplex_key("ws", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Text {
                    data: data.to_string(),
                })
                .map_err(|_| AppError::NodeOffline("Node WebSocket is unavailable".to_string()));
        }
        self.manager.send_ws_proxy_text(node_id, session_id, data)
    }

    pub fn send_ws_proxy_binary(
        &self,
        node_id: &str,
        session_id: &str,
        data: &[u8],
    ) -> AppResult<()> {
        if let Some(sender) = self
            .remote_duplex
            .get(&duplex_key("ws", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Data {
                    data: data.to_vec(),
                })
                .map_err(|_| AppError::NodeOffline("Node WebSocket is unavailable".to_string()));
        }
        self.manager.send_ws_proxy_binary(node_id, session_id, data)
    }

    pub fn send_ws_proxy_close(
        &self,
        node_id: &str,
        session_id: &str,
        code: Option<u16>,
        reason: Option<String>,
    ) -> AppResult<()> {
        if let Some((_, sender)) = self
            .remote_duplex
            .remove(&duplex_key("ws", node_id, session_id))
        {
            return sender
                .try_send(DuplexClientFrame::Close { code, reason })
                .map_err(|_| AppError::NodeOffline("Node WebSocket is unavailable".to_string()));
        }
        self.manager
            .send_ws_proxy_close(node_id, session_id, code, reason)
    }

    async fn open_remote_duplex(
        &self,
        base_url: url::Url,
        node_id: &str,
        operation: DuplexOpen,
        fence: NodeOwnerFence,
    ) -> Result<
        (
            mpsc::Sender<DuplexClientFrame>,
            mpsc::Receiver<DuplexServerFrame>,
            Option<String>,
        ),
        NodeProxyFailure,
    > {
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
        socket
            .send(TungsteniteMessage::Text(
                body.try_into().expect("serialized JSON is UTF-8"),
            ))
            .await
            .map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".to_string()))?;
        let first = tokio::time::timeout(self.duplex_handshake_timeout, socket.next())
            .await
            .ok()
            .flatten()
            .and_then(Result::ok)
            .and_then(tungstenite_json)
            .ok_or_else(|| {
                AppError::NodeOffline("Node owner replica rejected session".to_string())
            })?;
        let selected_protocol = match first {
            DuplexServerFrame::Opened { selected_protocol } => selected_protocol,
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
        let (outgoing_tx, mut outgoing_rx) =
            mpsc::channel::<DuplexClientFrame>(if machine_desktop { 8 } else { 256 });
        let (incoming_tx, incoming_rx) =
            mpsc::channel::<DuplexServerFrame>(if machine_desktop { 2 } else { 512 });
        let (mut sink, mut stream) = socket.split();
        crate::services::shutdown::process().spawn(async move {
            loop {
                tokio::select! {
                    _ = incoming_tx.closed() => break,
                    frame = outgoing_rx.recv() => match frame {
                        Some(frame) => {
                            if machine_desktop && let DuplexClientFrame::Data { data } = frame {
                                if sink.send(TungsteniteMessage::Binary(data.into())).await.is_err() { break; }
                                continue;
                            }
                            let Ok(json) = serde_json::to_string(&frame) else { break; };
                            if sink.send(TungsteniteMessage::Text(json.into())).await.is_err() { break; }
                        }
                        None => break,
                    },
                    frame = stream.next() => match frame {
                        Some(Ok(message)) => {
                            if machine_desktop && let TungsteniteMessage::Binary(data) = message {
                                let _ = incoming_tx.try_send(DuplexServerFrame::Data { data:data.to_vec() });
                                continue;
                            }
                            let Some(frame) = tungstenite_json(message) else { break; };
                            if incoming_tx.send(frame).await.is_err() { break; }
                        }
                        _ => break,
                    }
                }
            }
            let _ = sink.close().await;
        });
        Ok((outgoing_tx, incoming_rx, selected_protocol))
    }

    pub(crate) async fn exec_ssh_node_key_command(
        &self,
        node_id: &str,
        request: NodeSshNodeKeyExecRequest,
        signing_secret: Option<&[u8]>,
        permit: BillingEgressPermit,
    ) -> Result<NodeSshExecResult, NodeProxyFailure> {
        let signature = signing_secret.map(|secret| sign_ssh_node_exec_request(secret, &request));
        self.exec_prepared(node_id, ExecRequest::NodeKey { request, signature }, permit)
            .await
    }

    async fn exec_prepared(
        &self,
        node_id: &str,
        request: ExecRequest,
        permit: BillingEgressPermit,
    ) -> Result<NodeSshExecResult, NodeProxyFailure> {
        let target = self.owner_target(node_id).await.map_err(|error| {
            NodeHandover::for_failure(NodeProxyFailure::before_dispatch(error), None)
        })?;
        let previous = target.fence().connection_id.clone();
        let result = match target {
            OwnerTarget::Local { fence } => match request {
                ExecRequest::Cert { request, signature } => {
                    self.manager
                        .exec_ssh_command_prepared(
                            node_id,
                            request,
                            signature,
                            Some(&fence.connection_id),
                            permit,
                        )
                        .await
                }
                ExecRequest::NodeKey { request, signature } => {
                    self.manager
                        .exec_ssh_node_key_command_prepared(
                            node_id,
                            request,
                            signature,
                            Some(&fence.connection_id),
                            permit,
                        )
                        .await
                }
            },
            OwnerTarget::Remote { fence, base_url } => {
                let path = internal_path(node_id, "exec");
                let body =
                    serde_json::to_vec(&ExecEnvelope { fence, request }).map_err(|error| {
                        NodeProxyFailure::before_dispatch(AppError::Internal(format!(
                            "Failed to encode internal SSH request: {error}"
                        )))
                    })?;
                let response = self
                    .http_client
                    .post(
                        join_internal_url(&base_url, &path)
                            .map_err(NodeProxyFailure::before_dispatch)?,
                    )
                    .headers(self.auth.signed_headers("POST", &path, &body))
                    .body(body)
                    .send()
                    .await;
                match response {
                    Err(error) => Err(transport_failure(error)),
                    Ok(response) if !response.status().is_success() => Err(decode_proxy_failure(response).await),
                    Ok(response) => response.json().await.map_err(|_| NodeProxyFailure::after_dispatch(AppError::SshNodeExecChannelClosed("SSH command outcome is unknown because the owner response was incomplete".into()))),
                }
            }
        };
        result.map_err(|failure| NodeHandover::for_failure(failure, Some(previous)))
    }

    pub async fn send_credential_update(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
    ) -> AppResult<()> {
        self.send_command(
            node_id,
            NodeCommand::CredentialUpdate {
                params: params.clone(),
                timeout_ms: None,
            },
        )
        .await
    }

    pub async fn send_credential_update_and_wait(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        timeout: Duration,
    ) -> AppResult<()> {
        self.send_command(
            node_id,
            NodeCommand::CredentialUpdate {
                params: params.clone(),
                timeout_ms: Some(duration_millis(timeout)?),
            },
        )
        .await
    }

    pub async fn send_credential_remove(&self, node_id: &str, service_slug: &str) -> AppResult<()> {
        self.send_command(
            node_id,
            NodeCommand::CredentialRemove {
                version: None,
                service_slug: service_slug.to_string(),
                timeout_ms: None,
            },
        )
        .await
    }

    pub async fn send_credential_remove_and_wait(
        &self,
        node_id: &str,
        service_slug: &str,
        timeout: Duration,
    ) -> AppResult<()> {
        self.send_command(
            node_id,
            NodeCommand::CredentialRemove {
                version: None,
                service_slug: service_slug.to_string(),
                timeout_ms: Some(duration_millis(timeout)?),
            },
        )
        .await
    }

    pub async fn send_credential_remove_versioned(
        &self,
        node_id: &str,
        slug: &str,
        version: &CredentialVersion,
        timeout: Duration,
    ) -> AppResult<()> {
        self.send_command(
            node_id,
            NodeCommand::CredentialRemove {
                service_slug: slug.to_owned(),
                version: Some(version.clone()),
                timeout_ms: Some(duration_millis(timeout)?),
            },
        )
        .await
    }

    pub async fn send_pending_credentials_available(&self, node_id: &str) -> AppResult<()> {
        self.send_command(node_id, NodeCommand::PendingCredentialsAvailable)
            .await
    }

    pub(crate) async fn send_pending_credential_ciphertext(
        &self,
        node_id: &str,
        params: &PendingCredentialCiphertextParams<'_>,
    ) -> Result<(), NodeProxyFailure> {
        self.send_command_classified(
            node_id,
            NodeCommand::PendingCredentialCiphertext {
                pending_id: params.pending_id.to_string(),
                version: params.version.to_string(),
                admin_pubkey: params.admin_pubkey.to_string(),
                nonce: params.nonce.to_string(),
                ciphertext: params.ciphertext.to_string(),
            },
        )
        .await
    }

    async fn send_command(&self, node_id: &str, command: NodeCommand) -> AppResult<()> {
        self.send_command_classified(node_id, command)
            .await
            .map_err(|failure| failure.error)
    }

    async fn send_command_classified(
        &self,
        node_id: &str,
        command: NodeCommand,
    ) -> Result<(), NodeProxyFailure> {
        // Generation-aware credential writers and the enrollment queue own the retry.
        // Let the caller reconstruct the material and validate the pending row before a new send.
        let target = self
            .owner_target(node_id)
            .await
            .map_err(NodeProxyFailure::before_dispatch)?;
        let ciphertext = matches!(command, NodeCommand::PendingCredentialCiphertext { .. });
        match target {
            OwnerTarget::Local { fence } => {
                execute_local_command(&self.manager, node_id, &fence.connection_id, command)
                    .await
                    .map_err(|error| {
                        if ciphertext {
                            NodeProxyFailure::before_dispatch(error)
                        } else {
                            NodeProxyFailure::after_dispatch(error)
                        }
                    })
            }
            OwnerTarget::Remote { fence, base_url } => {
                let path = internal_path(node_id, "command");
                let body =
                    to_secret_string(&CommandEnvelope { fence, command }).map_err(|error| {
                        AppError::Internal(format!("Failed to encode node command: {error}"))
                    })?;
                let body = Bytes::from_owner(body);
                let response = self
                    .http_client
                    .post(join_internal_url(&base_url, &path)?)
                    .headers(self.auth.signed_headers("POST", &path, &body))
                    .body(body)
                    .send()
                    .await
                    .map_err(transport_failure)?;
                if ciphertext && !response.status().is_success() {
                    // For this command both protocol versions return an error only if try_send failed.
                    return Err(decode_proxy_failure(response).await);
                }
                let _: EmptyResponse = decode_control_response(response).await?;
                Ok(())
            }
        }
    }

    /// Erasure retains the owner fence until terminal close is acknowledged.
    /// Unlike administrative best-effort invalidation, a failed remote call
    /// leaves a durable retry address instead of losing the drain obligation.
    pub(crate) async fn drain_inactive(&self, node: &Node) -> AppResult<()> {
        if node.is_active {
            return Err(AppError::Conflict(
                "Node drain requires closed admission".into(),
            ));
        }
        if let Some(owner) = node.connection_owner.as_ref() {
            let fence = NodeOwnerFence::from_owner(&node.id, owner);
            if fence.instance_name == self.identity.instance_name
                && fence.generation_id == self.identity.generation_id
            {
                self.manager
                    .disconnect_connection_if(
                        &node.id,
                        &fence.connection_id,
                        4006,
                        "Account erasure",
                    )
                    .await;
            } else {
                self.remote_disconnect(
                    validated_owner_url(&owner.internal_base_url)?,
                    fence.clone(),
                    4006,
                    "Account erasure",
                )
                .await?;
            }
            crate::services::node_owner_service::release(&self.db, &fence).await?;
        }
        self.manager
            .disconnect_connection(&node.id, 4006, "Account erasure")
            .await;
        Ok(())
    }

    pub async fn disconnect(&self, node_id: &str, code: u16, reason: &str) -> AppResult<bool> {
        self.disconnect_with_audit(node_id, code, reason, None)
            .await
    }

    pub async fn disconnect_with_audit(
        &self,
        node_id: &str,
        code: u16,
        reason: &str,
        audit_intent: Option<crate::models::security_effect_intent::SecurityEffectIntent>,
    ) -> AppResult<bool> {
        let Some(owner) = crate::services::node_owner_service::invalidate_current_with_audit(
            &self.db,
            node_id,
            audit_intent,
        )
        .await?
        else {
            return Ok(false);
        };
        let fence = owner.fence;
        if fence.instance_name == self.identity.instance_name
            && fence.generation_id == self.identity.generation_id
        {
            return Ok(self
                .manager
                .disconnect_connection_if(node_id, &fence.connection_id, code, reason)
                .await);
        }
        self.remote_disconnect(
            validated_owner_url(&owner.internal_base_url)?,
            fence,
            code,
            reason,
        )
        .await
    }

    async fn remote_disconnect(
        &self,
        base_url: url::Url,
        fence: NodeOwnerFence,
        code: u16,
        reason: &str,
    ) -> AppResult<bool> {
        let path = internal_path(&fence.node_id, "disconnect");
        let body = serde_json::to_vec(&DisconnectEnvelope {
            fence,
            code,
            reason: reason.to_string(),
        })
        .map_err(|error| AppError::Internal(format!("Failed to encode disconnect: {error}")))?;
        let response = self
            .http_client
            .post(join_internal_url(&base_url, &path)?)
            .headers(self.auth.signed_headers("POST", &path, &body))
            .body(body)
            .send()
            .await
            .map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".to_string()))?;
        let result: DisconnectResponse = decode_json_response(response).await?;
        Ok(result.disconnected)
    }
}

enum OwnerTarget {
    Local {
        fence: NodeOwnerFence,
    },
    Remote {
        fence: NodeOwnerFence,
        base_url: url::Url,
    },
}

impl OwnerTarget {
    fn fence(&self) -> &NodeOwnerFence {
        match self {
            Self::Local { fence } | Self::Remote { fence, .. } => fence,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ProxyEnvelope {
    fence: NodeOwnerFence,
    request: NodeProxyRequest,
    signature: Option<NodeRequestSignature>,
}

#[derive(Serialize, Deserialize)]
struct MachineEnvelope<P = serde_json::Value> {
    fence: NodeOwnerFence,
    request: nyxid_machine::Request<P>,
}

#[derive(Serialize, Deserialize)]
struct ExecEnvelope {
    fence: NodeOwnerFence,
    request: ExecRequest,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ExecRequest {
    Cert {
        request: NodeSshExecRequest,
        signature: Option<NodeRequestSignature>,
    },
    NodeKey {
        request: NodeSshNodeKeyExecRequest,
        signature: Option<NodeRequestSignature>,
    },
}

#[derive(Serialize, Deserialize)]
struct CommandEnvelope {
    fence: NodeOwnerFence,
    command: NodeCommand,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum NodeCommand {
    CredentialUpdate {
        params: CredentialUpdateParams,
        timeout_ms: Option<u64>,
    },
    CredentialRemove {
        #[serde(default, flatten)]
        version: Option<CredentialVersion>,
        service_slug: String,
        timeout_ms: Option<u64>,
    },
    PendingCredentialsAvailable,
    PendingCredentialCiphertext {
        pending_id: String,
        version: String,
        admin_pubkey: String,
        nonce: String,
        ciphertext: String,
    },
}

#[derive(Serialize, Deserialize)]
struct DisconnectEnvelope {
    fence: NodeOwnerFence,
    code: u16,
    reason: String,
}

#[derive(Serialize, Deserialize)]
struct CancelEnvelope {
    fence: NodeOwnerFence,
    request_id: String,
}

#[derive(Serialize, Deserialize)]
struct EmptyResponse {
    ok: bool,
}

#[derive(Serialize, Deserialize)]
struct DisconnectResponse {
    disconnected: bool,
}

#[derive(Serialize, Deserialize)]
struct DuplexEnvelope {
    fence: NodeOwnerFence,
    operation: DuplexOpen,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DuplexOpen {
    MachineDesktop {
        session_id: String,
    },
    SshTunnel {
        request: NodeSshTunnelRequest,
        signature: Option<NodeRequestSignature>,
    },
    WebTerminal {
        request: NodeWebTerminalRequest,
        signature: Option<NodeRequestSignature>,
    },
    WsProxy {
        request: NodeWsProxyRequest,
        signature: Option<NodeRequestSignature>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DuplexClientFrame {
    Data {
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
    Text {
        data: String,
    },
    Resize {
        cols: u32,
        rows: u32,
    },
    Close {
        code: Option<u16>,
        reason: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DuplexServerFrame {
    Opened {
        selected_protocol: Option<String>,
    },
    Data {
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
    Text {
        data: String,
    },
    Injected {
        trigger_kind: String,
        frame_index: usize,
    },
    Closed {
        code: Option<u16>,
        reason: Option<String>,
        error: Option<String>,
    },
    Failed {
        failure: WireFailure,
    },
}

#[derive(Serialize, Deserialize)]
struct WireFailure {
    code: WireErrorCode,
    dispatched: bool,
    max_bytes: Option<usize>,
    error_code: Option<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireErrorCode {
    NodeOffline,
    NodeProxyTimeout,
    NodeCredentialMissing,
    NodeHttpSignatureUnsupported,
    RequestBodyTooLarge,
    SshNodeKeyMissing,
    SshHostKeyMismatch,
    SshNodeExecChannelClosed,
    SshAuthModeUnsupported,
    ClientDisconnected,
    Internal,
}

#[derive(Clone, Copy)]
struct InternalDuplexConfig {
    max_message_bytes: usize,
    handshake_timeout: Duration,
}

pub fn internal_router(
    dispatch: Arc<NodeDispatch>,
    max_body_bytes: usize,
    handshake_timeout: Duration,
) -> Router {
    Router::new()
        .route("/internal/v1/nodes/{node_id}/proxy", post(internal_proxy))
        .route(
            "/internal/v1/nodes/{node_id}/proxy-upload",
            post(internal_proxy_upload),
        )
        .route(
            "/internal/v1/nodes/{node_id}/proxy-cancel",
            post(internal_proxy_cancel),
        )
        .route("/internal/v1/nodes/{node_id}/exec", post(internal_exec))
        .route(
            "/internal/v1/nodes/{node_id}/machine",
            post(internal_machine),
        )
        .route(
            "/internal/v1/nodes/{node_id}/command",
            post(internal_command),
        )
        .route(
            "/internal/v1/nodes/{node_id}/disconnect",
            post(internal_disconnect),
        )
        .route("/internal/v1/nodes/{node_id}/duplex", get(internal_duplex))
        .layer(axum::Extension(InternalDuplexConfig {
            max_message_bytes: max_body_bytes,
            handshake_timeout,
        }))
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .with_state(dispatch)
}

async fn internal_duplex(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    axum::Extension(config): axum::Extension<InternalDuplexConfig>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let path = internal_path(&node_id, "duplex");
    let Some(authenticated_body) = dispatch
        .auth
        .authenticate_headers(&headers, "GET", &path)
        .await
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    upgrade
        .max_message_size(config.max_message_bytes)
        .on_upgrade(crate::services::shutdown::process().upgrade_callback(
            move |socket| async move {
                serve_internal_duplex(
                    dispatch,
                    node_id,
                    authenticated_body,
                    config.handshake_timeout,
                    socket,
                )
                .await;
            },
        ))
}

async fn serve_internal_duplex(
    dispatch: Arc<NodeDispatch>,
    node_id: String,
    authenticated_body: crate::services::internal_auth::AuthenticatedBody,
    handshake_timeout: Duration,
    mut socket: WebSocket,
) {
    let Ok(Some(Ok(AxumWsMessage::Text(first)))) =
        tokio::time::timeout(handshake_timeout, socket.next()).await
    else {
        return;
    };
    if !authenticated_body.matches(first.as_bytes()) {
        let _ = socket.close().await;
        return;
    }
    let Ok(envelope) = serde_json::from_str::<DuplexEnvelope>(&first) else {
        let _ = socket.close().await;
        return;
    };
    if !authorize_live_local_fence(&dispatch, &node_id, &envelope.fence).await {
        let _ = send_axum_json(
            &mut socket,
            &DuplexServerFrame::Failed {
                failure: encode_wire_failure(
                    &AppError::NodeOffline("Owner fence refused".into()),
                    false,
                ),
            },
        )
        .await;
        return;
    }
    let expected_connection_id = envelope.fence.connection_id;
    match envelope.operation {
        DuplexOpen::MachineDesktop { session_id } => {
            if uuid::Uuid::parse_str(&session_id).is_err() {
                return;
            }
            let Ok(mut receiver) = dispatch.manager.desktop_stream(
                &node_id,
                &session_id,
                Some(&expected_connection_id),
            ) else {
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
        DuplexOpen::SshTunnel { request, signature } => {
            let session_id = request.session_id.clone();
            match dispatch
                .manager
                .open_ssh_tunnel_prepared(
                    &node_id,
                    request,
                    signature,
                    Some(&expected_connection_id),
                    crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                )
                .await
            {
                Ok(receiver) => {
                    if send_axum_json(
                        &mut socket,
                        &DuplexServerFrame::Opened {
                            selected_protocol: None,
                        },
                    )
                    .await
                    {
                        bridge_internal_ssh(
                            &dispatch.manager,
                            &node_id,
                            &session_id,
                            receiver,
                            socket,
                        )
                        .await;
                    }
                }
                Err(failure) => {
                    let _ = send_axum_json(
                        &mut socket,
                        &DuplexServerFrame::Failed {
                            failure: encode_wire_failure(&failure.error, failure.dispatched),
                        },
                    )
                    .await;
                }
            }
        }
        DuplexOpen::WebTerminal { request, signature } => {
            let session_id = request.session_id.clone();
            match dispatch
                .manager
                .open_web_terminal_prepared(
                    &node_id,
                    request,
                    signature,
                    Some(&expected_connection_id),
                    crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                )
                .await
            {
                Ok(receiver) => {
                    if send_axum_json(
                        &mut socket,
                        &DuplexServerFrame::Opened {
                            selected_protocol: None,
                        },
                    )
                    .await
                    {
                        bridge_internal_terminal(
                            &dispatch.manager,
                            &node_id,
                            &session_id,
                            receiver,
                            socket,
                        )
                        .await;
                    }
                }
                Err(failure) => {
                    let _ = send_axum_json(
                        &mut socket,
                        &DuplexServerFrame::Failed {
                            failure: encode_wire_failure(&failure.error, failure.dispatched),
                        },
                    )
                    .await;
                }
            }
        }
        DuplexOpen::WsProxy { request, signature } => {
            let session_id = request.session_id.clone();
            match dispatch
                .manager
                .open_ws_proxy_prepared(
                    &node_id,
                    request,
                    signature,
                    Some(&expected_connection_id),
                    crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                )
                .await
            {
                Ok(session) => {
                    if send_axum_json(
                        &mut socket,
                        &DuplexServerFrame::Opened {
                            selected_protocol: session.selected_protocol,
                        },
                    )
                    .await
                    {
                        bridge_internal_ws_proxy(
                            &dispatch.manager,
                            &node_id,
                            &session_id,
                            session.frames,
                            socket,
                        )
                        .await;
                    }
                }
                Err(failure) => {
                    let _ = send_axum_json(
                        &mut socket,
                        &DuplexServerFrame::Failed {
                            failure: encode_wire_failure(&failure.error, failure.dispatched),
                        },
                    )
                    .await;
                }
            }
        }
    }
}

async fn bridge_internal_ssh(
    manager: &NodeWsManager,
    node_id: &str,
    session_id: &str,
    mut receiver: mpsc::Receiver<SshTunnelChunk>,
    mut socket: WebSocket,
) {
    loop {
        tokio::select! {
            inbound = socket.next() => match inbound.and_then(Result::ok).and_then(axum_json) {
                Some(DuplexClientFrame::Data { data })
                    if manager.send_ssh_tunnel_data(node_id, session_id, &data).is_err() => { break; }
                Some(DuplexClientFrame::Close { .. }) | None => break,
                _ => {}
            },
            outbound = receiver.recv() => match outbound {
                Some(SshTunnelChunk::Data(data)) => {
                    if !send_axum_json(&mut socket, &DuplexServerFrame::Data { data }).await { break; }
                }
                Some(SshTunnelChunk::Closed(error)) => {
                    let _ = send_axum_json(&mut socket, &DuplexServerFrame::Closed {
                        code: None,
                        reason: None,
                        error,
                    }).await;
                    break;
                }
                None => break,
            }
        }
    }
    let _ = manager.close_ssh_tunnel(node_id, session_id);
    let _ = socket.close().await;
}

async fn bridge_internal_terminal(
    manager: &NodeWsManager,
    node_id: &str,
    session_id: &str,
    mut receiver: mpsc::Receiver<WebTerminalChunk>,
    mut socket: WebSocket,
) {
    loop {
        tokio::select! {
            inbound = socket.next() => match inbound.and_then(Result::ok).and_then(axum_json) {
                Some(DuplexClientFrame::Data { data })
                    if manager.send_web_terminal_data(node_id, session_id, &data).is_err() => { break; }
                Some(DuplexClientFrame::Resize { cols, rows })
                    if manager.send_web_terminal_resize(node_id, session_id, cols, rows).is_err() => { break; }
                Some(DuplexClientFrame::Close { .. }) | None => break,
                _ => {}
            },
            outbound = receiver.recv() => match outbound {
                Some(WebTerminalChunk::Data(data)) => {
                    if !send_axum_json(&mut socket, &DuplexServerFrame::Data { data }).await { break; }
                }
                Some(WebTerminalChunk::Closed(error)) => {
                    let _ = send_axum_json(&mut socket, &DuplexServerFrame::Closed {
                        code: None,
                        reason: None,
                        error,
                    }).await;
                    break;
                }
                None => break,
            }
        }
    }
    let _ = manager.close_web_terminal(node_id, session_id);
    let _ = socket.close().await;
}

async fn bridge_internal_ws_proxy(
    manager: &NodeWsManager,
    node_id: &str,
    session_id: &str,
    mut receiver: mpsc::Receiver<WsProxyFrame>,
    mut socket: WebSocket,
) {
    let mut close_code = None;
    let mut close_reason = None;
    loop {
        tokio::select! {
            inbound = socket.next() => match inbound.and_then(Result::ok).and_then(axum_json) {
                Some(DuplexClientFrame::Data { data })
                    if manager.send_ws_proxy_binary(node_id, session_id, &data).is_err() => { break; }
                Some(DuplexClientFrame::Text { data })
                    if manager.send_ws_proxy_text(node_id, session_id, &data).is_err() => { break; }
                Some(DuplexClientFrame::Close { code, reason }) => {
                    close_code = code;
                    close_reason = reason;
                    break;
                }
                None => break,
                _ => {}
            },
            outbound = receiver.recv() => match outbound {
                Some(WsProxyFrame::Text(data)) => {
                    if !send_axum_json(&mut socket, &DuplexServerFrame::Text { data }).await { break; }
                }
                Some(WsProxyFrame::Binary(data)) => {
                    if !send_axum_json(&mut socket, &DuplexServerFrame::Data { data }).await { break; }
                }
                Some(WsProxyFrame::Injected { trigger_kind, frame_index }) => {
                    if !send_axum_json(&mut socket, &DuplexServerFrame::Injected { trigger_kind, frame_index }).await { break; }
                }
                Some(WsProxyFrame::Closed { code, reason }) => {
                    let _ = send_axum_json(&mut socket, &DuplexServerFrame::Closed {
                        code,
                        reason,
                        error: None,
                    }).await;
                    break;
                }
                Some(WsProxyFrame::Error(error)) => {
                    let _ = send_axum_json(&mut socket, &DuplexServerFrame::Closed {
                        code: None,
                        reason: None,
                        error: Some(error),
                    }).await;
                    break;
                }
                None => break,
            }
        }
    }
    let _ = manager.send_ws_proxy_close(node_id, session_id, close_code, close_reason);
    let _ = socket.close().await;
}

async fn send_axum_json<T: Serialize>(socket: &mut WebSocket, value: &T) -> bool {
    let Ok(json) = serde_json::to_string(value) else {
        return false;
    };
    socket.send(AxumWsMessage::Text(json.into())).await.is_ok()
}

fn axum_json<T: for<'de> Deserialize<'de>>(message: AxumWsMessage) -> Option<T> {
    match message {
        AxumWsMessage::Text(text) => serde_json::from_str(&text).ok(),
        _ => None,
    }
}

fn tungstenite_json<T: for<'de> Deserialize<'de>>(message: TungsteniteMessage) -> Option<T> {
    match message {
        TungsteniteMessage::Text(text) => serde_json::from_str(&text).ok(),
        _ => None,
    }
}

fn duplex_key(kind: &str, node_id: &str, session_id: &str) -> String {
    format!("{kind}:{node_id}:{session_id}")
}

async fn internal_proxy(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = internal_path(&node_id, "proxy");
    if !dispatch
        .auth
        .authenticate(&headers, "POST", &path, &body)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<ProxyEnvelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !authorize_live_local_fence(&dispatch, &node_id, &envelope.fence).await {
        return fence_refusal();
    }
    let request_id = envelope.request.request_id.clone();
    let expected_connection_id = envelope.fence.connection_id;
    let result = dispatch
        .manager
        .send_proxy_request_classified_prepared(
            &node_id,
            envelope.request,
            envelope.signature,
            Some(&expected_connection_id),
            crate::services::billing::route_inventory::internal_node_dispatch_permit(),
        )
        .await;
    proxy_result_response(dispatch, node_id, request_id, result).await
}

async fn internal_proxy_upload(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    request: axum::http::Request<Body>,
) -> Response {
    let encoded = request
        .headers()
        .get("x-nyxid-upload-open")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if encoded.len() > 64 * 1024 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut envelope = zeroize::Zeroizing::new(Vec::new());
    if base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode_vec(encoded, &mut envelope)
        .is_err()
    {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = internal_path(&node_id, "proxy-upload");
    if !dispatch
        .auth
        .authenticate(request.headers(), "POST", &path, &envelope)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<
        MachineEnvelope<nyxid_service_adapters::secret_json::WireJson>,
    >(&envelope) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if envelope.request.node_id != node_id
        || !matches!(
            envelope.request.operation,
            nyxid_machine::Operation::ProxyUpload
                | nyxid_machine::Operation::SaveAttachment
                | nyxid_machine::Operation::ShareFile
        )
        || !authorize_live_local_fence(&dispatch, &node_id, &envelope.fence).await
    {
        return fence_refusal();
    }
    let limit = envelope.request.parameters.0["max_bytes"]
        .as_u64()
        .unwrap_or(0)
        .min(crate::services::machine_gateway_service::GIT_MAX_BYTES as u64)
        as usize;
    let (body, _meter) =
        match crate::services::machine_gateway_service::stream_upload(request, limit) {
            Ok(upload) => upload,
            Err(error) => return error.into_response(),
        };
    let request_id = envelope.request.request_id.clone();
    let result = dispatch
        .manager
        .proxy_upload(envelope.request, body, Some(&envelope.fence.connection_id))
        .await;
    proxy_result_response(dispatch, node_id, request_id, result).await
}

async fn proxy_result_response(
    dispatch: Arc<NodeDispatch>,
    node_id: String,
    request_id: String,
    result: Result<ProxyResponseType, NodeProxyFailure>,
) -> Response {
    match result {
        Ok(ProxyResponseType::Complete(response)) => proxy_response(
            "complete",
            response.status,
            &response.headers,
            Body::from(response.body),
        ),
        Ok(ProxyResponseType::Streaming(mut rx)) => {
            let first = rx.recv().await;
            let Some(StreamChunk::Start { status, headers }) = first else {
                return wire_failure_response(
                    AppError::NodeOffline("Node stream closed before start".to_string()),
                    true,
                );
            };
            let manager = dispatch.manager.clone();
            let stream_node_id = node_id.clone();
            let stream = async_stream::stream! {
                let _guard = ProxyCancellationGuard {
                    manager,
                    node_id: stream_node_id,
                    request_id,
                };
                while let Some(chunk) = rx.recv().await {
                    match chunk {
                        StreamChunk::Data(data) => yield Ok::<Bytes, std::io::Error>(Bytes::from(data)),
                        StreamChunk::End => break,
                        StreamChunk::Error(message) => {
                            yield Err(std::io::Error::other(message));
                            break;
                        }
                        StreamChunk::Start { .. } => {
                            yield Err(std::io::Error::other("duplicate node stream start"));
                            break;
                        }
                    }
                }
            };
            proxy_response("streaming", status, &headers, Body::from_stream(stream))
        }
        Err(failure) => wire_failure_response(failure.error, failure.dispatched),
    }
}

async fn internal_proxy_cancel(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = internal_path(&node_id, "proxy-cancel");
    if !dispatch
        .auth
        .authenticate(&headers, "POST", &path, &body)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<CancelEnvelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if envelope.fence.node_id != node_id
        || envelope.fence.instance_name != dispatch.identity.instance_name
        || envelope.fence.generation_id != dispatch.identity.generation_id
    {
        return StatusCode::CONFLICT.into_response();
    }
    match dispatch.manager.cancel_proxy_request_if(
        &node_id,
        &envelope.fence.connection_id,
        &envelope.request_id,
    ) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}

async fn internal_machine(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = internal_path(&node_id, "machine");
    if !dispatch
        .auth
        .authenticate(&headers, "POST", &path, &body)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<MachineEnvelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if envelope.request.node_id != node_id
        || !authorize_live_local_fence(&dispatch, &node_id, &envelope.fence).await
    {
        return fence_refusal();
    }
    json_result(
        dispatch
            .manager
            .machine_request(envelope.request, Some(&envelope.fence.connection_id))
            .await,
    )
}

async fn internal_exec(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = internal_path(&node_id, "exec");
    if !dispatch
        .auth
        .authenticate(&headers, "POST", &path, &body)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<ExecEnvelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !authorize_live_local_fence(&dispatch, &node_id, &envelope.fence).await {
        return fence_refusal();
    }
    let expected_connection_id = envelope.fence.connection_id;
    let permit = crate::services::billing::route_inventory::internal_node_dispatch_permit();
    let result = match envelope.request {
        ExecRequest::Cert { request, signature } => {
            dispatch
                .manager
                .exec_ssh_command_prepared(
                    &node_id,
                    request,
                    signature,
                    Some(&expected_connection_id),
                    permit,
                )
                .await
        }
        ExecRequest::NodeKey { request, signature } => {
            dispatch
                .manager
                .exec_ssh_node_key_command_prepared(
                    &node_id,
                    request,
                    signature,
                    Some(&expected_connection_id),
                    permit,
                )
                .await
        }
    };
    match result {
        Ok(result) => axum::Json(result).into_response(),
        Err(failure) => wire_failure_response(failure.error, failure.dispatched),
    }
}

async fn internal_command(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = internal_path(&node_id, "command");
    if !dispatch
        .auth
        .authenticate(&headers, "POST", &path, &body)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<CommandEnvelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !authorize_live_local_fence(&dispatch, &node_id, &envelope.fence).await {
        return fence_refusal();
    }
    match execute_local_command(
        &dispatch.manager,
        &node_id,
        &envelope.fence.connection_id,
        envelope.command,
    )
    .await
    {
        Ok(()) => axum::Json(EmptyResponse { ok: true }).into_response(),
        Err(error) => wire_failure_response(error, false),
    }
}

async fn internal_disconnect(
    State(dispatch): State<Arc<NodeDispatch>>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = internal_path(&node_id, "disconnect");
    if !dispatch
        .auth
        .authenticate(&headers, "POST", &path, &body)
        .await
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(envelope) = serde_json::from_slice::<DisconnectEnvelope>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if envelope.fence.node_id != node_id
        || envelope.fence.instance_name != dispatch.identity.instance_name
        || envelope.fence.generation_id != dispatch.identity.generation_id
    {
        return StatusCode::CONFLICT.into_response();
    }
    let disconnected = dispatch
        .manager
        .disconnect_connection_if(
            &node_id,
            &envelope.fence.connection_id,
            envelope.code,
            &envelope.reason,
        )
        .await;
    axum::Json(DisconnectResponse { disconnected }).into_response()
}

async fn authorize_live_local_fence(
    dispatch: &NodeDispatch,
    node_id: &str,
    fence: &NodeOwnerFence,
) -> bool {
    fence.node_id == node_id
        && fence.instance_name == dispatch.identity.instance_name
        && fence.generation_id == dispatch.identity.generation_id
        && dispatch
            .manager
            .has_connection(node_id, &fence.connection_id)
        && crate::services::node_owner_service::matches_live_fence(
            &dispatch.db,
            fence,
            chrono::Utc::now(),
        )
        .await
        .unwrap_or(false)
}

async fn execute_local_command(
    manager: &NodeWsManager,
    node_id: &str,
    connection_id: &str,
    command: NodeCommand,
) -> AppResult<()> {
    match command {
        NodeCommand::CredentialUpdate { params, timeout_ms } => match timeout_ms {
            Some(timeout) => {
                manager
                    .send_credential_update_and_wait_if(
                        node_id,
                        &params,
                        Duration::from_millis(timeout),
                        connection_id,
                    )
                    .await
            }
            None => manager.send_credential_update_if(node_id, &params, connection_id),
        },
        NodeCommand::CredentialRemove {
            version,
            service_slug,
            timeout_ms,
        } => match timeout_ms {
            Some(timeout) => {
                manager
                    .send_credential_remove_and_wait_if(
                        node_id,
                        &service_slug,
                        Duration::from_millis(timeout),
                        connection_id,
                        version.as_ref(),
                    )
                    .await
            }
            None => manager.send_credential_remove_if(
                node_id,
                &service_slug,
                connection_id,
                version.as_ref(),
            ),
        },
        NodeCommand::PendingCredentialsAvailable => {
            manager.send_pending_credentials_available_if(node_id, connection_id)
        }
        NodeCommand::PendingCredentialCiphertext {
            pending_id,
            version,
            admin_pubkey,
            nonce,
            ciphertext,
        } => manager.send_pending_credential_ciphertext_if(
            node_id,
            &PendingCredentialCiphertextParams {
                pending_id: &pending_id,
                version: &version,
                admin_pubkey: &admin_pubkey,
                nonce: &nonce,
                ciphertext: &ciphertext,
            },
            connection_id,
        ),
    }
}

struct ProxyCancellationGuard {
    manager: Arc<NodeWsManager>,
    node_id: String,
    request_id: String,
}

struct RemoteProxyCancellationGuard {
    request: Option<reqwest::RequestBuilder>,
}

impl RemoteProxyCancellationGuard {
    fn disarm(&mut self) {
        self.request = None;
    }
}

impl Drop for RemoteProxyCancellationGuard {
    fn drop(&mut self) {
        let Some(request) = self.request.take() else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            crate::services::shutdown::process().spawn_cleanup(async move {
                let _ = request.send().await;
            });
        }
    }
}

impl Drop for ProxyCancellationGuard {
    fn drop(&mut self) {
        self.manager
            .cancel_proxy_request(&self.node_id, &self.request_id);
    }
}

fn proxy_response(
    kind: &'static str,
    status: u16,
    headers: &[(String, String)],
    body: Body,
) -> Response {
    let encoded_headers = base64::engine::general_purpose::STANDARD
        .encode(serde_json::to_vec(headers).expect("proxy response headers serialize"));
    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(INTERNAL_PROXY_KIND, HeaderValue::from_static(kind));
    if let Ok(value) = HeaderValue::from_str(&status.to_string()) {
        response.headers_mut().insert(INTERNAL_PROXY_STATUS, value);
    }
    match HeaderValue::from_str(&encoded_headers) {
        Ok(value) => {
            response.headers_mut().insert(INTERNAL_PROXY_HEADERS, value);
        }
        Err(_) => {
            return wire_failure_response(
                AppError::Internal("Node response headers are too large".to_string()),
                true,
            );
        }
    }
    response
}

fn decode_proxy_headers(headers: &HeaderMap) -> AppResult<Vec<(String, String)>> {
    let encoded = headers
        .get(INTERNAL_PROXY_HEADERS)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            AppError::NodeOffline("Invalid response from node owner replica".to_string())
        })?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| {
            AppError::NodeOffline("Invalid response from node owner replica".to_string())
        })?;
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::NodeOffline("Invalid response from node owner replica".to_string()))
}

fn wire_failure_response(error: AppError, dispatched: bool) -> Response {
    let failure = encode_wire_failure(&error, dispatched);
    let mut response = (StatusCode::BAD_GATEWAY, axum::Json(failure)).into_response();
    response.headers_mut().insert(
        HeaderName::from_static(INTERNAL_DISPATCHED),
        HeaderValue::from_static(if dispatched { "true" } else { "false" }),
    );
    response
}

fn json_result<T: Serialize>(result: AppResult<T>) -> Response {
    match result {
        Ok(value) => axum::Json(value).into_response(),
        Err(error) => wire_failure_response(error, true),
    }
}

fn encode_wire_failure(error: &AppError, dispatched: bool) -> WireFailure {
    let (code, max_bytes, error_code) = match error {
        AppError::NodeOffline(_) => (WireErrorCode::NodeOffline, None, None),
        AppError::NodeProxyTimeout => (WireErrorCode::NodeProxyTimeout, None, None),
        AppError::NodeCredentialDestinationMismatch => {
            (WireErrorCode::Internal, None, Some(error.error_code()))
        }
        AppError::NodeHttpSignatureUnsupported => {
            (WireErrorCode::NodeHttpSignatureUnsupported, None, None)
        }
        AppError::NodeCredentialMissing(_) => (WireErrorCode::NodeCredentialMissing, None, None),
        AppError::RequestBodyTooLarge { max_bytes, .. } => {
            (WireErrorCode::RequestBodyTooLarge, Some(*max_bytes), None)
        }
        AppError::SshNodeKeyMissing(_) => (WireErrorCode::SshNodeKeyMissing, None, None),
        AppError::SshHostKeyMismatch(_) => (WireErrorCode::SshHostKeyMismatch, None, None),
        AppError::SshNodeExecChannelClosed(_) => {
            (WireErrorCode::SshNodeExecChannelClosed, None, None)
        }
        AppError::SshAuthModeUnsupportedForOperation(_) => {
            (WireErrorCode::SshAuthModeUnsupported, None, None)
        }
        AppError::ClientDisconnected => (WireErrorCode::ClientDisconnected, None, None),
        _ => (WireErrorCode::Internal, None, None),
    };
    WireFailure {
        code,
        dispatched,
        max_bytes,
        error_code,
    }
}

fn decode_wire_failure(failure: WireFailure) -> AppError {
    match failure.code {
        WireErrorCode::NodeOffline => AppError::NodeOffline("Node is unavailable".to_string()),
        WireErrorCode::NodeProxyTimeout => AppError::NodeProxyTimeout,
        WireErrorCode::Internal if failure.error_code == Some(8014) => {
            AppError::NodeCredentialDestinationMismatch
        }
        WireErrorCode::NodeHttpSignatureUnsupported => AppError::NodeHttpSignatureUnsupported,
        WireErrorCode::NodeCredentialMissing => {
            AppError::NodeCredentialMissing("Node credential is unavailable".to_string())
        }
        WireErrorCode::RequestBodyTooLarge => AppError::RequestBodyTooLarge {
            max_bytes: failure.max_bytes.unwrap_or(0),
            context: "Node proxy".to_string(),
        },
        WireErrorCode::SshNodeKeyMissing => {
            AppError::SshNodeKeyMissing("Node SSH key is unavailable".to_string())
        }
        WireErrorCode::SshHostKeyMismatch => {
            AppError::SshHostKeyMismatch("SSH host key mismatch".to_string())
        }
        WireErrorCode::SshNodeExecChannelClosed => {
            AppError::SshNodeExecChannelClosed("Node SSH channel closed".to_string())
        }
        WireErrorCode::SshAuthModeUnsupported => AppError::SshAuthModeUnsupportedForOperation(
            "SSH authentication mode is unsupported".to_string(),
        ),
        WireErrorCode::ClientDisconnected => AppError::ClientDisconnected,
        WireErrorCode::Internal => AppError::Internal("Internal node dispatch failed".to_string()),
    }
}

async fn decode_proxy_failure(response: reqwest::Response) -> NodeProxyFailure {
    if response.status() == StatusCode::CONFLICT
        && response
            .headers()
            .get(FENCE_REFUSED)
            .is_some_and(|v| v == "true")
    {
        return NodeProxyFailure::before_dispatch(AppError::NodeOffline(
            "Node owner replica rejected the request".into(),
        ));
    }
    let unsent = response.status() == StatusCode::BAD_GATEWAY
        && response
            .headers()
            .get(INTERNAL_DISPATCHED)
            .is_some_and(|v| v == "false");
    match response.json::<WireFailure>().await {
        Ok(failure) if unsent && !failure.dispatched => {
            NodeProxyFailure::before_dispatch(decode_wire_failure(failure))
        }
        Ok(failure) => NodeProxyFailure::after_dispatch(decode_wire_failure(failure)),
        Err(_) => NodeProxyFailure::after_dispatch(AppError::NodeOffline(
            "Node owner replica rejected the request".into(),
        )),
    }
}

async fn decode_json_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
) -> AppResult<T> {
    if response.status().is_success() {
        return response.json::<T>().await.map_err(|_| {
            AppError::NodeOffline("Invalid response from node owner replica".to_string())
        });
    }
    match response.json::<WireFailure>().await {
        Ok(failure) => Err(decode_wire_failure(failure)),
        Err(_) => Err(AppError::NodeOffline(
            "Node owner replica rejected the request".to_string(),
        )),
    }
}

fn internal_path(node_id: &str, operation: &str) -> String {
    format!("{INTERNAL_PATH_PREFIX}/{node_id}/{operation}")
}

fn validated_owner_url(raw: &str) -> AppResult<url::Url> {
    let url = url::Url::parse(raw)
        .map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".to_string()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AppError::NodeOffline(
            "Node owner replica is unavailable".to_string(),
        ));
    }
    Ok(url)
}

fn join_internal_url(base: &url::Url, path: &str) -> AppResult<url::Url> {
    base.join(path)
        .map_err(|_| AppError::NodeOffline("Node owner replica is unavailable".to_string()))
}

fn duration_millis(duration: Duration) -> AppResult<u64> {
    u64::try_from(duration.as_millis())
        .map_err(|_| AppError::Internal("Node command timeout is too large".to_string()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerRoute {
    Local,
    Remote,
    Unavailable,
}

pub fn route_for_owner(
    identity: &ReplicaIdentity,
    owner: &NodeConnectionOwner,
    exact_local_connection_exists: bool,
) -> OwnerRoute {
    if owner.instance_name == identity.instance_name
        && owner.generation_id == identity.generation_id
    {
        if exact_local_connection_exists {
            OwnerRoute::Local
        } else {
            OwnerRoute::Unavailable
        }
    } else {
        OwnerRoute::Remote
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::node::NodeConnectionOwner;
    use chrono::{Duration, Utc};

    #[tokio::test]
    async fn older_node_owner_relays_location_headers() {
        let headers = vec![
            (
                "Location".to_owned(),
                "https://files.example/export".to_owned(),
            ),
            ("Operation-Location".into(), "/jobs/1".into()),
            ("Content-Location".into(), "result".into()),
            ("etag".into(), "version".into()),
        ];
        for kind in ["complete", "streaming"] {
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(serde_json::to_vec(&headers).unwrap());
            let envelope = axum::http::Response::builder()
                .header(INTERNAL_PROXY_KIND, kind)
                .header(INTERNAL_PROXY_STATUS, "302")
                .header(INTERNAL_PROXY_HEADERS, encoded)
                .body(reqwest::Body::from(""))
                .unwrap();
            let result = NodeDispatch::decode_proxy_response(envelope.into(), "request".into())
                .await
                .unwrap();
            match result {
                ProxyResponseType::Complete(response) => assert_eq!(response.headers, headers),
                ProxyResponseType::Streaming(mut rx) => {
                    let Some(StreamChunk::Start {
                        headers: received, ..
                    }) = rx.recv().await
                    else {
                        panic!("expected stream headers")
                    };
                    assert_eq!(received, headers);
                }
            }
        }
    }

    fn owner(instance_name: &str, generation_id: &str) -> NodeConnectionOwner {
        let now = Utc::now();
        NodeConnectionOwner {
            retirement_hash_v1: None,
            handover_pending: false,
            http_signature_v2: false,
            proxy_upload_v1: false,
            http_cancellation: false,
            instance_name: instance_name.to_string(),
            generation_id: generation_id.to_string(),
            connection_id: "connection-a".to_string(),
            internal_base_url: "http://10.0.0.8:3002".to_string(),
            claimed_at: now,
            renewed_at: now,
            expires_at: now + Duration::seconds(30),
            credential_ack_correlation: true,
            credential_target_update_v1: false,
            remote_credential_crypto_v1: true,
            machine_execution_approval_v1: false,
            proxy_max_body_size: Some(1024),
            capabilities_resolved: true,
        }
    }

    #[test]
    fn routing_requires_the_exact_local_process_and_connection() {
        let identity = crate::services::node_owner_service::ReplicaIdentity {
            instance_name: "backend-a".to_string(),
            generation_id: "generation-a".to_string(),
            internal_base_url: "http://10.0.0.7:3002".to_string(),
        };
        let local = owner("backend-a", "generation-a");
        let stale_process = owner("backend-a", "generation-old");
        let remote = owner("backend-b", "generation-b");

        assert_eq!(route_for_owner(&identity, &local, true), OwnerRoute::Local);
        assert_eq!(
            route_for_owner(&identity, &local, false),
            OwnerRoute::Unavailable
        );
        assert_eq!(
            route_for_owner(&identity, &stale_process, true),
            OwnerRoute::Remote
        );
        assert_eq!(
            route_for_owner(&identity, &remote, false),
            OwnerRoute::Remote
        );
    }
}

use crate::crypto::secret_json::SecretJson;
use crate::models::default_request_header::SecretHeaders;
use nyxid_service_adapters::SecretText;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use base64::Engine;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::errors::{AppError, AppResult};
use crate::models::ws_frame_injection::WsFrameInjection;

const STREAM_BUFFER_CAPACITY: usize = 1024;
const SSH_TUNNEL_BUFFER_CAPACITY: usize = 256;
const WEB_TERMINAL_BUFFER_CAPACITY: usize = 256;
const WS_PROXY_BUFFER_CAPACITY: usize = 512;
/// Existing node agents use tungstenite's 16 MiB frame cap. With a one-frame
/// base64 JSON request, 11 MiB is the largest conservative raw-body bound.
const LEGACY_NODE_PROXY_MAX_BODY_SIZE: usize = 11 * 1024 * 1024;
pub(crate) const NODE_PROXY_MESSAGE_OVERHEAD_BYTES: usize = 1024 * 1024;

fn proxy_cancellation_key(node_id: &str, request_id: &str) -> String {
    format!("{}:{node_id}{request_id}", node_id.len())
}

pub(crate) fn node_proxy_ws_message_size_limit(raw_body_limit: usize) -> usize {
    let encoded_body_limit = (raw_body_limit / 3).saturating_mul(4).saturating_add(
        if raw_body_limit.is_multiple_of(3) {
            0
        } else {
            4
        },
    );
    encoded_body_limit.saturating_add(NODE_PROXY_MESSAGE_OVERHEAD_BYTES)
}

pub(crate) mod base64_bytes {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(serde::de::Error::custom)
    }
}

mod optional_base64_bytes {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S>(bytes: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        bytes
            .as_ref()
            .map(|value| base64::engine::general_purpose::STANDARD.encode(value))
            .serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<String>::deserialize(deserializer)?
            .map(|encoded| {
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(serde::de::Error::custom)
            })
            .transpose()
    }
}

/// Request sent to a node via WebSocket.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeProxyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub request_id: String,
    pub service_id: String,
    pub service_slug: String,
    pub base_url: String,
    pub method: String,
    pub path: SecretText,
    pub query: Option<SecretText>,
    pub headers: SecretHeaders,
    /// Raw bytes (serialized to base64 in WS message)
    #[serde(default, with = "optional_base64_bytes")]
    pub body: Option<Vec<u8>>,
}

/// Request sent to a node to open an SSH TCP tunnel.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeSshTunnelRequest {
    pub session_id: String,
    pub service_id: String,
    pub host: String,
    pub port: u16,
}

/// Response received from a node via WebSocket (non-streaming).
#[derive(Serialize, Deserialize)]
pub struct NodeProxyResponse {
    pub request_id: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A chunk in a streaming proxy response.
pub enum StreamChunk {
    /// Beginning of stream: status code and headers
    Start {
        status: u16,
        headers: Vec<(String, String)>,
    },
    /// A chunk of response data
    Data(Vec<u8>),
    /// End of stream
    End,
    /// Stream error
    Error(String),
}

/// Result of sending a proxy request: either a complete response or a streaming channel.
pub enum ProxyResponseType {
    /// Standard request/response (v1 behavior)
    Complete(NodeProxyResponse),
    /// Streaming response: chunks arrive through the channel
    Streaming(NodeProxyStream),
}

/// Owns only the receiver and a pending-request cancellation guard. A stream
/// observer must not retain a sender: dropping the last transport sender is a
/// terminal signal used by overflow and connection removal.
pub struct NodeProxyStream {
    receiver: mpsc::Receiver<StreamChunk>,
    _guard: Option<PendingProxyGuard>,
}
impl NodeProxyStream {
    pub async fn recv(&mut self) -> Option<StreamChunk> {
        self.receiver.recv().await
    }
}
impl From<mpsc::Receiver<StreamChunk>> for NodeProxyStream {
    fn from(receiver: mpsc::Receiver<StreamChunk>) -> Self {
        Self {
            receiver,
            _guard: None,
        }
    }
}

/// Failure from the node proxy transport annotated with the mutation-safety
/// boundary. Once `dispatched` is true, the node may have delivered the
/// request downstream even if NyxID never received a response.
#[derive(Debug)]
pub(crate) struct NodeProxyFailure {
    pub error: AppError,
    pub dispatched: bool,
    pub handover: Option<super::node_dispatch::NodeHandover>,
}

impl NodeProxyFailure {
    pub(crate) fn into_ssh_error(self) -> AppError {
        match self.error {
            AppError::NodeOffline(_) | AppError::NodeProxyTimeout if self.dispatched => {
                AppError::SshNodeExecChannelClosed(
                    "SSH command outcome is unknown because its result was lost".into(),
                )
            }
            error => error,
        }
    }

    pub(crate) fn before_dispatch(error: AppError) -> Self {
        Self {
            error,
            dispatched: false,
            handover: None,
        }
    }

    pub(crate) fn after_dispatch(error: AppError) -> Self {
        Self {
            error,
            dispatched: true,
            handover: None,
        }
    }
}

/// A chunk in a node-backed SSH tunnel.
#[derive(Debug)]
pub enum SshTunnelChunk {
    Data(Vec<u8>),
    Closed(Option<String>),
}

/// A chunk in a node-backed web terminal session.
#[derive(Debug)]
pub enum WebTerminalChunk {
    Data(Vec<u8>),
    Closed(Option<String>),
}

pub(crate) enum NodeProxyOutcome {
    DestinationMismatch,
    Response(ProxyResponseType),
    RetryableFailure {
        message: String,
        /// Machine-readable classifier echoed from the node's
        /// `proxy_error.reason` field. Lets the backend distinguish
        /// "node is up but can't complete the request" (e.g.
        /// `credential_missing`) from "node is genuinely offline".
        /// `None` means the node didn't advertise a reason (older
        /// agents) or the failure originated on the backend.
        reason: Option<String>,
    },
}

/// A pending proxy request that may receive a single response or a stream.
pub(crate) enum PendingRequest {
    /// Waiting for the first correlated response, which may be either complete
    /// or a live streaming receiver.
    Awaiting(oneshot::Sender<NodeProxyOutcome>),
    /// Streaming response: sends chunks through an mpsc channel
    Streaming(mpsc::Sender<StreamChunk>),
}

pub(crate) enum PendingSshTunnel {
    Awaiting(oneshot::Sender<AppResult<mpsc::Receiver<SshTunnelChunk>>>),
    Active(mpsc::Sender<SshTunnelChunk>),
}

/// A frame in a node-backed WS proxy session.
#[derive(Debug)]
pub enum WsProxyFrame {
    /// Text WS frame from downstream.
    Text(String),
    /// Binary WS frame from downstream.
    Binary(Vec<u8>),
    /// Node reports that it injected a WS auth frame locally.
    Injected {
        trigger_kind: String,
        frame_index: usize,
    },
    /// Downstream closed the WS connection.
    Closed {
        code: Option<u16>,
        reason: Option<String>,
    },
    /// Error from downstream.
    Error(String),
}

pub struct NodeWsProxySession {
    pub frames: mpsc::Receiver<WsProxyFrame>,
    pub selected_protocol: Option<String>,
}

pub(crate) enum PendingWsProxy {
    Awaiting(oneshot::Sender<AppResult<NodeWsProxySession>>),
    Active(mpsc::Sender<WsProxyFrame>),
}

/// Request sent to a node to open a WS proxy connection.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeWsProxyRequest {
    pub session_id: String,
    pub service_slug: String,
    pub base_url: String,
    pub path: SecretText,
    pub query: Option<SecretText>,
    pub headers: SecretHeaders,
    pub ws_frame_injections: Vec<WsFrameInjection>,
}

pub(crate) enum PendingWebTerminal {
    Awaiting(oneshot::Sender<AppResult<mpsc::Receiver<WebTerminalChunk>>>),
    Active(mpsc::Sender<WebTerminalChunk>),
}

pub(crate) type PendingSshExec = oneshot::Sender<NodeSshExecResult>;

const SSH_NODE_EXEC_MAX_OUTPUT_BYTES: usize = 1_048_576;

#[derive(Default)]
struct PendingSshNodeExecStream {
    stdout: String,
    stderr: String,
}

/// Request sent to a node to execute an SSH command.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeSshExecRequest {
    pub request_id: String,
    pub host: String,
    pub port: u16,
    pub principal: String,
    pub private_key_pem: zeroize::Zeroizing<String>,
    pub certificate_openssh: String,
    pub command: String,
    pub timeout_secs: u32,
}

/// Request sent to a node to execute an SSH command using a node-local key.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeSshNodeKeyExecRequest {
    pub request_id: String,
    pub service_slug: String,
    pub principal: String,
    pub command: String,
    pub timeout_secs: u32,
    pub target_host: Option<String>,
    pub target_port: Option<u16>,
    pub host_key_sha256: Option<String>,
}

/// Result received from a node after SSH command execution.
#[derive(Debug, Serialize, Deserialize)]
pub struct NodeSshExecResult {
    pub request_id: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub error: Option<String>,
    pub error_code: Option<u32>,
}

/// Request sent to a node to open a web terminal session.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeWebTerminalRequest {
    pub session_id: String,
    pub service_id: String,
    pub service_slug: String,
    pub auth_mode: NodeWebTerminalAuthMode,
    pub host: String,
    pub port: u16,
    pub principal: String,
    pub cols: u32,
    pub rows: u32,
}

/// SSH credential mode for a node-backed web terminal.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeWebTerminalAuthMode {
    Cert {
        private_key_pem: zeroize::Zeroizing<String>,
        certificate_openssh: String,
    },
    NodeKey,
}

/// Node-protocol HMAC fields computed by the ingress replica. The signing
/// secret never crosses the internal forwarding plane.
#[derive(Clone, Serialize, Deserialize)]
pub struct NodeRequestSignature {
    pub timestamp: String,
    pub nonce: String,
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination_signature: Option<String>,
}

fn select_destination_signature(
    mut prepared: Option<NodeRequestSignature>,
    required: bool,
) -> Result<Option<NodeRequestSignature>, NodeProxyFailure> {
    if required {
        let error = || {
            NodeProxyFailure::before_dispatch(AppError::Forbidden(
                "Destination signature required by node".into(),
            ))
        };
        let signed = prepared.as_mut().ok_or_else(error)?;
        signed.signature = signed.destination_signature.take().ok_or_else(error)?;
    }
    Ok(prepared)
}

impl fmt::Debug for NodeRequestSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeRequestSignature")
            .field("timestamp", &self.timestamp)
            .field("nonce", &self.nonce)
            .field("signature", &"[REDACTED]")
            .finish()
    }
}

/// Outbound command for a node connection writer task.
#[derive(Clone)]
pub(crate) enum NodeOutboundMessage {
    Text(zeroize::Zeroizing<String>),
    Binary(Vec<u8>),
    Close { code: u16, reason: String },
}

/// Handle for sending messages to a connected node.
struct NodeConnection {
    destination_binding_v1: bool,
    desktop_streams: DashMap<String, tokio::sync::broadcast::Sender<Arc<Vec<u8>>>>,
    /// UUID for this exact WebSocket. It fences a reconnect handled by the
    /// same process from teardown performed by the older reader task.
    connection_id: String,
    /// Bounded channel to send WS messages to the node's write task (H4).
    /// Prevents memory exhaustion from slow/malicious nodes.
    tx: mpsc::Sender<NodeOutboundMessage>,
    /// Out-of-band lifecycle signal: never blocked by a full outbound queue.
    close_tx: tokio::sync::watch::Sender<Option<NodeOutboundMessage>>,
    /// Pending proxy request correlation map
    pending: Arc<DashMap<String, PendingRequest>>,
    proxy_dispatch_gate: Arc<std::sync::Mutex<()>>,
    /// Pending and active SSH tunnel sessions keyed by session_id
    ssh_tunnels: Arc<DashMap<String, PendingSshTunnel>>,
    /// Pending and active web terminal sessions keyed by session_id
    web_terminals: Arc<DashMap<String, PendingWebTerminal>>,
    /// Pending SSH exec requests keyed by request_id
    ssh_exec_requests: Arc<DashMap<String, PendingSshExec>>,
    machine_requests: Arc<DashMap<String, oneshot::Sender<nyxid_machine::Response>>>,
    machine_profile: Arc<std::sync::Mutex<Option<nyxid_machine::MachineProfile>>>,
    /// Accumulated node-key SSH exec chunks keyed by request_id
    ssh_node_exec_streams: Arc<DashMap<String, PendingSshNodeExecStream>>,
    /// Pending and active WS proxy sessions keyed by session_id
    ws_proxies: Arc<DashMap<String, PendingWsProxy>>,
    /// Pending `credential_update` / `credential_remove` acks keyed by
    /// the `request_id` the backend assigned when the frame was sent.
    /// Resolved by `handlers/node_ws::CredentialUpdateAck` when the
    /// node echoes the `request_id` back. Enables strict delivery
    /// semantics: callers that want to gate a DB commit on node-side
    /// persistence await the oneshot with a timeout.
    credential_acks: Arc<DashMap<String, oneshot::Sender<CredentialAckOutcome>>>,
    /// Per-connection capability flags advertised by the node in its
    /// `status_update` message. Strict ack-wait on credential pushes
    /// only runs when the node has advertised
    /// `credential_ack_correlation`; older agents that don't know
    /// about the `request_id` echo fall back to fire-and-forget
    /// delivery (twenty-seventh-round Codex P2). Arc so shallow
    /// clones share writes after the deep auth handshake.
    capabilities: Arc<std::sync::Mutex<NodeCapabilitiesFlags>>,
    /// Set to `true` once the node has sent its first `status_update`
    /// after the WS handshake — whether or not the frame carried a
    /// `capabilities` field. Callers that need to know "has the
    /// capability negotiation finished?" (e.g. strict credential
    /// push) wait on this instead of checking the flag state
    /// directly, avoiding a race where `PUT /keys` lands after auth
    /// but before the first `status_update` arrives and wrongly
    /// treats an upgraded agent as legacy
    /// (twenty-ninth-round Codex P2).
    capabilities_resolved: Arc<AtomicBool>,
    /// Broadcasts capability resolution to anyone awaiting it. Paired
    /// with `capabilities_resolved` so late waiters see the flag
    /// immediately without having to block. Arc + `notify_waiters`
    /// wakes every waiter on state transition.
    capability_notify: Arc<tokio::sync::Notify>,
}

/// Negotiated capability flags. Default is "legacy agent": every
/// feature disabled, preserving pre-migration behavior for nodes that
/// haven't been upgraded yet.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct NodeCapabilitiesFlags {
    pub http_cancellation: bool,
    pub http_signature_v2: bool,
    pub proxy_upload_v1: bool,
    pub credential_ack_correlation: bool,
    pub credential_target_update_v1: bool,
    pub remote_credential_crypto_v1: bool,
    pub machine_execution_approval_v1: bool,
    pub proxy_max_body_size: Option<usize>,
}

/// Live dispatch state for a node WebSocket session on this backend process.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NodeSessionInfo {
    pub is_connected: bool,
    pub capabilities_resolved: bool,
    pub capabilities: NodeCapabilitiesFlags,
}

impl NodeSessionInfo {
    pub(crate) fn disconnected() -> Self {
        Self {
            is_connected: false,
            capabilities_resolved: false,
            capabilities: NodeCapabilitiesFlags::default(),
        }
    }
}

pub(crate) type NodeConnectionRegistration = (
    Arc<DashMap<String, PendingRequest>>,
    tokio::sync::watch::Receiver<Option<NodeOutboundMessage>>,
);

/// In-memory WebSocket connection manager for credential nodes.
pub struct NodeWsManager {
    /// Active connections: node_id -> NodeConnection
    connections: DashMap<String, NodeConnection>,
    /// Serialize MongoDB claim + local publication for the same node. Weak
    /// entries are pruned on acquisition so retired node IDs do not accumulate.
    connection_setup_locks: std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>,
    >,
    /// Proxy request timeout in seconds
    proxy_timeout_secs: u64,
    /// Maximum concurrent authenticated WebSocket connections
    max_connections: usize,
    pending_handshakes: Arc<tokio::sync::Semaphore>,
    /// Reservations held after authentication through socket teardown.
    connection_reservations: AtomicUsize,
    cancelled_proxy_requests: DashMap<String, std::time::Instant>,
    cluster_dispatch:
        std::sync::OnceLock<std::sync::Weak<crate::services::node_dispatch::NodeDispatch>>,
}

pub struct NodeConnectionReservation {
    manager: Arc<NodeWsManager>,
}

impl Drop for NodeConnectionReservation {
    fn drop(&mut self) {
        self.manager
            .connection_reservations
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// JSON message sent from NyxID to a node for a proxy request.
#[derive(Serialize)]
struct WsProxyRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature_version: Option<u8>,
    #[serde(rename = "type")]
    msg_type: &'static str,
    request_id: String,
    service_id: String,
    service_slug: String,
    base_url: String,
    method: String,
    path: SecretText,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<SecretText>,
    headers: SecretJson,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    /// HMAC signing fields
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

/// JSON message for heartbeat ping.
#[derive(Debug, Serialize)]
struct WsHeartbeatPing {
    #[serde(rename = "type")]
    msg_type: &'static str,
    timestamp: String,
}

#[derive(Debug, Serialize)]
struct WsSshTunnelOpen {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    service_id: String,
    host: String,
    port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

#[derive(Serialize)]
struct WsSshTunnelData {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    data: String,
}

#[derive(Debug, Serialize)]
struct WsSshTunnelClose {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
}

/// JSON ws_proxy_open sent to node.
#[derive(Serialize)]
struct WsProxyOpen {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    service_slug: String,
    base_url: String,
    path: SecretText,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<SecretText>,
    headers: SecretJson,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ws_frame_injections: Vec<WsFrameInjection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

/// JSON ws_proxy_text sent to node.
#[derive(Serialize)]
struct WsProxyTextMsg {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    data: String,
}

/// JSON ws_proxy_binary sent to node (base64-encoded payload).
#[derive(Serialize)]
struct WsProxyBinaryMsg {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    data: String,
}

/// JSON ws_proxy_close sent to node.
#[derive(Debug, Serialize)]
struct WsProxyCloseMsg {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize)]
struct WsSshExec {
    #[serde(rename = "type")]
    msg_type: &'static str,
    request_id: String,
    host: String,
    port: u16,
    principal: String,
    auth_mode: &'static str,
    private_key_pem: zeroize::Zeroizing<String>,
    certificate_openssh: String,
    command: String,
    timeout_secs: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hmac: Option<String>,
}

#[derive(Debug, Serialize)]
struct WsSshExecCancel {
    #[serde(rename = "type")]
    msg_type: &'static str,
    request_id: String,
}

#[derive(Debug, Serialize)]
struct WsSshNodeExecOpen {
    #[serde(skip_serializing_if = "Option::is_none")]
    signature_version: Option<u8>,
    #[serde(rename = "type")]
    msg_type: &'static str,
    request_id: String,
    service_slug: String,
    principal: String,
    auth_mode: &'static str,
    command: String,
    timeout_secs: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_key_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hmac: Option<String>,
}

struct PendingProxyGuard {
    request_id: String,
    tx: mpsc::Sender<NodeOutboundMessage>,
    close_tx: tokio::sync::watch::Sender<Option<NodeOutboundMessage>>,
    pending: Arc<DashMap<String, PendingRequest>>,
    armed: bool,
    capabilities: Arc<std::sync::Mutex<NodeCapabilitiesFlags>>,
}

fn send_proxy_cancel(
    tx: &mpsc::Sender<NodeOutboundMessage>,
    close_tx: &tokio::sync::watch::Sender<Option<NodeOutboundMessage>>,
    request_id: &str,
    capabilities: &std::sync::Mutex<NodeCapabilitiesFlags>,
) {
    if !capabilities
        .lock()
        .is_ok_and(|flags| flags.http_cancellation)
    {
        return;
    }
    let message =
        serde_json::json!({ "type": "proxy_cancel", "request_id": request_id }).to_string();
    if tx
        .try_send(NodeOutboundMessage::Text((message).into()))
        .is_err()
    {
        let _ = close_tx.send(Some(NodeOutboundMessage::Close {
            code: 1011,
            reason: "HTTP cancellation channel unavailable".into(),
        }));
    }
}

impl PendingProxyGuard {
    fn new(conn: &NodeConnection, request_id: &str) -> Self {
        Self {
            request_id: request_id.into(),
            tx: conn.tx.clone(),
            close_tx: conn.close_tx.clone(),
            pending: conn.pending.clone(),
            armed: true,
            capabilities: conn.capabilities.clone(),
        }
    }
}

impl Drop for PendingProxyGuard {
    fn drop(&mut self) {
        if self.armed && self.pending.remove(&self.request_id).is_some() {
            send_proxy_cancel(
                &self.tx,
                &self.close_tx,
                &self.request_id,
                &self.capabilities,
            );
        }
    }
}

struct PendingSshExecGuard {
    request_id: String,
    tx: mpsc::Sender<NodeOutboundMessage>,
    requests: Arc<DashMap<String, PendingSshExec>>,
    streams: Arc<DashMap<String, PendingSshNodeExecStream>>,
    armed: bool,
}

impl PendingSshExecGuard {
    fn new(conn: &NodeConnection, request_id: String) -> Self {
        Self {
            request_id,
            tx: conn.tx.clone(),
            requests: Arc::clone(&conn.ssh_exec_requests),
            streams: Arc::clone(&conn.ssh_node_exec_streams),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingSshExecGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        self.requests.remove(&self.request_id);
        self.streams.remove(&self.request_id);

        let Ok(message) = crate::crypto::secret_json::to_secret_string(&WsSshExecCancel {
            msg_type: "ssh_exec_cancel",
            request_id: self.request_id.clone(),
        }) else {
            return;
        };
        let outbound = NodeOutboundMessage::Text(message);
        match self.tx.try_send(outbound) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(outbound)) => {
                let tx = self.tx.clone();
                if tokio::runtime::Handle::try_current().is_ok() {
                    crate::services::shutdown::process().spawn_cleanup(async move {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_millis(100),
                            tx.send(outbound),
                        )
                        .await;
                    });
                }
            }
        }
    }
}

#[derive(Serialize)]
struct WsWebTerminalOpen {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    service_id: String,
    service_slug: String,
    auth_mode: &'static str,
    host: String,
    port: u16,
    principal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    private_key_pem: Option<zeroize::Zeroizing<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    certificate_openssh: Option<String>,
    cols: u32,
    rows: u32,
    term: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hmac: Option<String>,
}

#[derive(Serialize)]
struct WsWebTerminalData {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    data: String,
}

#[derive(Debug, Serialize)]
struct WsWebTerminalResize {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
    cols: u32,
    rows: u32,
}

#[derive(Debug, Serialize)]
struct WsWebTerminalClose {
    #[serde(rename = "type")]
    msg_type: &'static str,
    session_id: String,
}

/// JSON proxy_response from node.
#[derive(Deserialize)]
pub struct WsProxyResponseMsg {
    pub request_id: String,
    pub status: u16,
    #[serde(default)]
    pub headers: serde_json::Value,
    #[serde(default)]
    pub body: Option<String>,
}

/// JSON proxy_error from node.
#[derive(Debug, Deserialize)]
pub struct WsProxyErrorMsg {
    pub request_id: String,
    pub error: String,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub retryable: bool,
    /// Optional machine-readable classifier (e.g. `"credential_missing"`).
    /// Older node agents omit this field; the backend falls back to
    /// the generic `NodeOffline` path in that case.
    #[serde(default)]
    pub reason: Option<String>,
}

/// JSON proxy_response_start from node (streaming).
#[derive(Deserialize)]
pub struct WsProxyResponseStartMsg {
    pub request_id: String,
    pub status: u16,
    #[serde(default)]
    pub headers: serde_json::Value,
}

/// JSON proxy_response_chunk from node (streaming).
#[derive(Deserialize)]
pub struct WsProxyResponseChunkMsg {
    pub request_id: String,
    #[serde(default)]
    pub data: Option<String>,
}

/// JSON proxy_response_end from node (streaming).
#[derive(Debug, Deserialize)]
pub struct WsProxyResponseEndMsg {
    pub request_id: String,
}

/// JSON ssh_tunnel_opened from node.
#[derive(Debug, Deserialize)]
pub struct WsSshTunnelOpenedMsg {
    pub session_id: String,
}

/// JSON ssh_tunnel_data from node.
#[derive(Deserialize)]
pub struct WsSshTunnelDataMsg {
    pub session_id: String,
    #[serde(default)]
    pub data: Option<String>,
}

/// JSON ssh_tunnel_closed from node.
#[derive(Debug, Deserialize)]
pub struct WsSshTunnelClosedMsg {
    pub session_id: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// JSON ws_proxy_opened from node.
#[derive(Debug, Deserialize)]
pub struct WsProxyOpenedInbound {
    pub session_id: String,
    #[serde(default)]
    pub selected_protocol: Option<String>,
}

/// JSON ws_proxy_text from node.
#[derive(Debug, Deserialize)]
pub struct WsProxyTextInbound {
    pub session_id: String,
    pub data: String,
}

/// JSON ws_proxy_binary from node (base64-encoded payload).
#[derive(Debug, Deserialize)]
pub struct WsProxyBinaryInbound {
    pub session_id: String,
    pub data: String,
}

/// JSON ws_proxy_closed from node.
#[derive(Debug, Deserialize)]
pub struct WsProxyClosedInbound {
    pub session_id: String,
    #[serde(default)]
    pub code: Option<u16>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// JSON ws_proxy_error from node.
#[derive(Debug, Deserialize)]
pub struct WsProxyErrorInbound {
    pub session_id: String,
    pub error: String,
}

/// JSON ws_frame_injected from node.
#[derive(Debug, Deserialize)]
pub struct WsFrameInjectedInbound {
    #[serde(rename = "request_id", alias = "session_id")]
    pub session_id: String,
    pub trigger_kind: String,
    pub frame_index: usize,
}

/// JSON ssh_exec_result from node.
#[derive(Debug, Deserialize)]
pub struct WsSshExecResultMsg {
    pub request_id: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stderr: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: Option<u32>,
}

/// JSON ssh_node_exec_data from node.
#[derive(Debug, Deserialize)]
pub struct WsSshNodeExecDataMsg {
    pub request_id: String,
    #[serde(default)]
    pub stream: Option<String>,
    #[serde(default)]
    pub data: Option<String>,
}

/// JSON ssh_node_exec_close from node.
#[derive(Debug, Deserialize)]
pub struct WsSshNodeExecCloseMsg {
    pub request_id: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub timed_out: bool,
}

/// JSON ssh_node_exec_error from node.
#[derive(Debug, Deserialize)]
pub struct WsSshNodeExecErrorMsg {
    pub request_id: String,
    pub error: String,
    #[serde(default)]
    pub error_code: Option<u32>,
    #[serde(default)]
    pub duration_ms: u64,
}

/// JSON web_terminal_started from node.
#[derive(Debug, Deserialize)]
pub struct WsWebTerminalStartedMsg {
    pub session_id: String,
}

/// JSON web_terminal_data from node.
#[derive(Debug, Deserialize)]
pub struct WsWebTerminalDataMsg {
    pub session_id: String,
    #[serde(default)]
    pub data: Option<String>,
}

/// JSON web_terminal_closed from node.
#[derive(Debug, Deserialize)]
pub struct WsWebTerminalClosedMsg {
    pub session_id: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: Option<u32>,
}

/// JSON message for pushing a credential update to a node. Includes an
/// optional `request_id` used by callers that want to await a node-
/// side `credential_update_ack` before treating the push as confirmed
/// (see `send_credential_update_and_wait`). Older node agents ignore
/// the field; newer ones echo it back in the ack.
#[derive(Serialize)]
struct WsCredentialUpdate {
    #[serde(default, flatten)]
    version: Option<CredentialVersion>,
    #[serde(rename = "type")]
    msg_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    service_slug: String,
    injection_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    header_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    header_value: Option<zeroize::Zeroizing<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    param_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    param_value: Option<zeroize::Zeroizing<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_revision: Option<i64>,
}

/// JSON message instructing a node to drop its local credential for a
/// given service slug. Sent when a `UserService` is reassigned from one
/// node to another so the prior node stops holding the secret. Includes
/// an optional `request_id` for ack-wait correlation.
#[derive(Serialize)]
struct WsCredentialRemove {
    #[serde(default, flatten)]
    version: Option<CredentialVersion>,
    #[serde(rename = "type")]
    msg_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    service_slug: String,
}

/// JSON message nudging a connected node to pull pending credential metadata.
#[derive(Debug, Serialize)]
struct WsPendingCredentialsAvailable {
    #[serde(rename = "type")]
    msg_type: &'static str,
}

#[derive(Serialize)]
struct WsPendingCredentialCiphertext<'a> {
    #[serde(rename = "type")]
    msg_type: &'static str,
    pending_id: &'a str,
    version: &'a str,
    admin_pubkey: &'a str,
    nonce: &'a str,
    ciphertext: &'a str,
}

/// Outcome of a `credential_update` / `credential_remove` ack from a
/// node agent. `Ok` means the node persisted the change; `Err` carries
/// the node's error message.
#[derive(Debug, Clone)]
pub enum CredentialAckOutcome {
    Ok,
    Versioned(CredentialVersion),
    Err(String),
}

/// Capability flags advertised by a node agent in its `status_update`
/// message. The backend uses these to decide whether to enable
/// features that require node-side cooperation (e.g., `request_id`
/// echo on credential acks). Old agents omit the `capabilities` field
/// entirely; deserialisation sees `None`, so every flag defaults to
/// `false` and the backend falls back to legacy behavior (twenty-
/// seventh-round Codex P2).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct NodeCapabilitiesMsg {
    #[serde(default)]
    pub machine: Option<nyxid_machine::MachineProfile>,
    #[serde(default)]
    pub http_cancellation: bool,
    #[serde(default)]
    pub http_signature_v2: bool,
    #[serde(default)]
    pub proxy_upload_v1: bool,
    /// Node echoes the `request_id` from a `credential_update` /
    /// `credential_remove` frame back in the resulting
    /// `credential_update_ack`. Required for strict ack-wait on the
    /// `PUT /keys` push path; when absent, the backend falls back to
    /// fire-and-forget delivery.
    #[serde(default)]
    pub credential_ack_correlation: bool,
    #[serde(default)]
    pub credential_target_update_v1: bool,
    #[serde(default)]
    pub remote_credential_crypto_v1: bool,
    #[serde(default)]
    pub machine_execution_approval_v1: bool,
    /// Maximum raw HTTP request body that fits through this node's control WS.
    #[serde(default)]
    pub proxy_max_body_size: Option<usize>,
}

pub struct PendingCredentialCiphertextParams<'a> {
    pub pending_id: &'a str,
    pub version: &'a str,
    pub admin_pubkey: &'a str,
    pub nonce: &'a str,
    pub ciphertext: &'a str,
}

impl fmt::Debug for PendingCredentialCiphertextParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingCredentialCiphertextParams")
            .field("pending_id", &self.pending_id)
            .field("version", &self.version)
            .field("admin_pubkey", &"[REDACTED]")
            .field("nonce", &"[REDACTED]")
            .field("ciphertext", &"[REDACTED]")
            .finish()
    }
}

/// Delivery identity is metadata, but must never appear in Debug output.
#[derive(Clone, Serialize, Deserialize)]
pub struct CredentialVersion {
    pub credential_id: String,
    pub credential_generation: i64,
}
impl fmt::Debug for CredentialVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialVersion")
            .field("generation", &self.credential_generation)
            .finish_non_exhaustive()
    }
}
impl CredentialVersion {
    fn confirms(&self, expected: Option<&Self>) -> AppResult<()> {
        if expected.is_none_or(|expected| {
            self.credential_id == expected.credential_id
                && self.credential_generation >= expected.credential_generation
        }) {
            Ok(())
        } else {
            Err(AppError::NodeOffline(
                "Node has not persisted the requested credential generation".into(),
            ))
        }
    }
}

/// Parameters for pushing a credential update to a node.
#[derive(Clone, Serialize, Deserialize)]
pub struct CredentialUpdateParams {
    #[serde(default, flatten)]
    pub version: Option<CredentialVersion>,
    pub service_slug: String,
    pub injection_method: String,
    pub header_name: Option<String>,
    pub header_value: Option<zeroize::Zeroizing<String>>,
    pub param_name: Option<String>,
    pub param_value: Option<zeroize::Zeroizing<String>>,
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_revision: Option<i64>,
}

/// Map a retryable proxy failure from a node into the appropriate
/// [`AppError`] variant. A `reason` of `"credential_missing"` means the
/// node itself is reachable and functioning, but doesn't have a local
/// credential for the requested slug — a misconfiguration on the node,
/// not a transient outage. Surfacing that as `NodeCredentialMissing`
/// (HTTP 502 / code 8004) lets clients tell it apart from
/// `NodeOffline` (HTTP 503 / code 8001), which is what issue #418 asks
/// for. Every other reason (or `None` from older agents) still lands
/// in the generic `NodeOffline` bucket so fallback/retry behavior is
/// unchanged.
pub(crate) fn map_retryable_node_failure(message: String, reason: Option<&str>) -> AppError {
    match reason {
        Some("credential_missing") => AppError::NodeCredentialMissing(message),
        Some("machine_authority_stale") => AppError::MachineAuthorityStale,
        Some("machine_turn_stopped") => AppError::MachineTurnStopped,
        Some("owner_in_control") => AppError::MachineOwnerInControl,
        _ => AppError::NodeOffline(message),
    }
}

fn map_ssh_exec_result_error(message: String, code: Option<u32>, node_key: bool) -> AppError {
    match code {
        Some(8014) => AppError::NodeCredentialDestinationMismatch,
        Some(1011) => AppError::SshNodeKeyMissing(message),
        Some(1012) => AppError::SshHostKeyMismatch(message),
        Some(1013) => AppError::SshNodeExecChannelClosed(message),
        Some(1014) => AppError::SshPrincipalAmbiguous(message),
        Some(1015) => AppError::SshAuthModeUnsupportedForOperation(message),
        Some(_) => AppError::SshNodeExecChannelClosed(message),
        None if node_key => AppError::SshNodeExecChannelClosed(message),
        None => AppError::Internal(format!("Node SSH exec error: {message}")),
    }
}

fn append_lossy_capped(target: &mut String, chunk: &str) {
    let remaining = SSH_NODE_EXEC_MAX_OUTPUT_BYTES.saturating_sub(target.len());
    if remaining == 0 {
        return;
    }
    let take = chunk.len().min(remaining);
    let boundary = chunk.floor_char_boundary(take);
    target.push_str(&chunk[..boundary]);
}

/// Compute HMAC-SHA256 signature for a proxy request.
pub fn compute_hmac_signature(
    secret: &[u8],
    timestamp: &str,
    nonce: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: Option<&[u8]>,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let body_b64 = zeroize::Zeroizing::new(
        body.map(|b| {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(b)
        })
        .unwrap_or_default(),
    );
    let message = SecretText::from(
        [
            timestamp,
            nonce,
            method,
            path,
            query.unwrap_or(""),
            &body_b64,
        ]
        .join("\n"),
    );

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn compute_http_v2_signature(
    secret: &[u8],
    timestamp: &str,
    nonce: &str,
    request: &NodeProxyRequest,
) -> String {
    compute_http_destination_signature(secret, timestamp, nonce, request, "nyxid-node-http.v2")
}

fn compute_http_destination_signature(
    secret: &[u8],
    timestamp: &str,
    nonce: &str,
    request: &NodeProxyRequest,
    domain: &str,
) -> String {
    use base64::Engine;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let body = zeroize::Zeroizing::new(
        request
            .body
            .as_ref()
            .map(|body| base64::engine::general_purpose::STANDARD.encode(body))
            .unwrap_or_default(),
    );
    let message = crate::crypto::secret_json::to_secret_string(&[
        domain,
        timestamp,
        nonce,
        &request.service_id,
        &request.service_slug,
        request.target_id.as_deref().unwrap_or(""),
        &request.base_url,
        &request.method,
        request.path.as_str(),
        request.query.as_deref().unwrap_or(""),
        &body,
    ])
    .expect("string fields serialize to JSON");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_proxy_request(secret: &[u8], request: &NodeProxyRequest) -> NodeRequestSignature {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let nonce = uuid::Uuid::new_v4().to_string();
    let signature = if request.target_id.is_some() {
        compute_http_v2_signature(secret, &timestamp, &nonce, request)
    } else {
        compute_hmac_signature(
            secret,
            &timestamp,
            &nonce,
            &request.method,
            &request.path,
            request.query.as_deref(),
            request.body.as_deref(),
        )
    };
    NodeRequestSignature {
        destination_signature: request.target_id.is_none().then(|| {
            compute_http_destination_signature(
                secret,
                &timestamp,
                &nonce,
                request,
                "nyxid-node-http.v3",
            )
        }),
        timestamp,
        nonce,
        signature,
    }
}

/// Compute HMAC-SHA256 signature for an SSH tunnel open request.
pub fn compute_ssh_tunnel_hmac_signature(
    secret: &[u8],
    timestamp: &str,
    nonce: &str,
    session_id: &str,
    service_id: &str,
    host: &str,
    port: u16,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let message = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        timestamp, nonce, session_id, service_id, host, port
    );

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_ssh_tunnel_request(
    secret: &[u8],
    request: &NodeSshTunnelRequest,
) -> NodeRequestSignature {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let nonce = uuid::Uuid::new_v4().to_string();
    let signature = compute_ssh_tunnel_hmac_signature(
        secret,
        &timestamp,
        &nonce,
        &request.session_id,
        &request.service_id,
        &request.host,
        request.port,
    );
    NodeRequestSignature {
        destination_signature: None,
        timestamp,
        nonce,
        signature,
    }
}

/// Compute HMAC-SHA256 signature for a cert-mode SSH exec request.
/// Message format:
/// `{timestamp}\n{nonce}\n{request_id}\n{host}\n{port}\n{principal}\n{auth_mode}\n{sha256(command)}\n{sha256(certificate_openssh)}`.
pub struct SshExecHmacEnvelope<'a> {
    pub timestamp: &'a str,
    pub nonce: &'a str,
    pub request_id: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub principal: &'a str,
    pub auth_mode: &'a str,
    pub command: &'a str,
    pub certificate_openssh: &'a str,
}

pub fn compute_ssh_exec_hmac_signature(secret: &[u8], envelope: SshExecHmacEnvelope<'_>) -> String {
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};

    let command_hash = hex::encode(Sha256::digest(envelope.command.as_bytes()));
    let certificate_hash = hex::encode(Sha256::digest(envelope.certificate_openssh.as_bytes()));
    let message = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        envelope.timestamp,
        envelope.nonce,
        envelope.request_id,
        envelope.host,
        envelope.port,
        envelope.principal,
        envelope.auth_mode,
        command_hash,
        certificate_hash,
    );

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_ssh_exec_request(secret: &[u8], request: &NodeSshExecRequest) -> NodeRequestSignature {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let nonce = uuid::Uuid::new_v4().to_string();
    let signature = compute_ssh_exec_hmac_signature(
        secret,
        SshExecHmacEnvelope {
            timestamp: &timestamp,
            nonce: &nonce,
            request_id: &request.request_id,
            host: &request.host,
            port: request.port,
            principal: &request.principal,
            auth_mode: "cert",
            command: &request.command,
            certificate_openssh: &request.certificate_openssh,
        },
    );
    NodeRequestSignature {
        destination_signature: None,
        timestamp,
        nonce,
        signature,
    }
}

/// Compute HMAC-SHA256 signature for a node-key SSH exec request.
/// Message format:
/// `{timestamp}\n{nonce}\n{request_id}\n{service_slug}\n{principal}\n{auth_mode}\n{sha256(command)}`.
pub struct SshNodeExecHmacEnvelope<'a> {
    pub timestamp: &'a str,
    pub nonce: &'a str,
    pub request_id: &'a str,
    pub service_slug: &'a str,
    pub principal: &'a str,
    pub auth_mode: &'a str,
    pub command: &'a str,
}

pub fn compute_ssh_node_exec_hmac_signature(
    secret: &[u8],
    envelope: SshNodeExecHmacEnvelope<'_>,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};

    let command_hash = hex::encode(Sha256::digest(envelope.command.as_bytes()));
    let message = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}",
        envelope.timestamp,
        envelope.nonce,
        envelope.request_id,
        envelope.service_slug,
        envelope.principal,
        envelope.auth_mode,
        command_hash,
    );

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_ssh_node_exec_request(
    secret: &[u8],
    request: &NodeSshNodeKeyExecRequest,
) -> NodeRequestSignature {
    use hmac::Mac;
    let timestamp = chrono::Utc::now().to_rfc3339();
    let nonce = uuid::Uuid::new_v4().to_string();
    let signature = compute_ssh_node_exec_hmac_signature(
        secret,
        SshNodeExecHmacEnvelope {
            timestamp: &timestamp,
            nonce: &nonce,
            request_id: &request.request_id,
            service_slug: &request.service_slug,
            principal: &request.principal,
            auth_mode: "node_key",
            command: &request.command,
        },
    );
    NodeRequestSignature {
        destination_signature: Some(hex::encode(
            nyxid_machine::signing::ssh_destination_mac(
                secret,
                &signature,
                request.target_host.as_deref(),
                request.target_port,
            )
            .finalize()
            .into_bytes(),
        )),
        timestamp,
        nonce,
        signature,
    }
}

/// Compute HMAC-SHA256 signature for a web terminal open request.
/// Message format:
/// `{timestamp}\n{nonce}\n{session_id}\n{host}\n{port}\n{principal}\n{auth_mode}\n{service_slug}\n{sha256(auth_material)}`.
/// For cert terminals, `auth_material` is the OpenSSH user certificate. For
/// node-key terminals, the frame carries no private key, certificate, or host
/// key pin, so `auth_material` is the empty string.
pub struct WebTerminalHmacEnvelope<'a> {
    pub timestamp: &'a str,
    pub nonce: &'a str,
    pub session_id: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub principal: &'a str,
    pub auth_mode: &'a str,
    pub service_slug: &'a str,
    pub auth_material: &'a str,
}

pub fn compute_web_terminal_hmac_signature(
    secret: &[u8],
    envelope: WebTerminalHmacEnvelope<'_>,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};

    let auth_material_hash = hex::encode(Sha256::digest(envelope.auth_material.as_bytes()));
    let message = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        envelope.timestamp,
        envelope.nonce,
        envelope.session_id,
        envelope.host,
        envelope.port,
        envelope.principal,
        envelope.auth_mode,
        envelope.service_slug,
        auth_material_hash,
    );

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_web_terminal_request(
    secret: &[u8],
    request: &NodeWebTerminalRequest,
) -> NodeRequestSignature {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let nonce = uuid::Uuid::new_v4().to_string();
    let (auth_mode, auth_material) = match &request.auth_mode {
        NodeWebTerminalAuthMode::Cert {
            certificate_openssh,
            ..
        } => ("cert", certificate_openssh.as_str()),
        NodeWebTerminalAuthMode::NodeKey => ("node_key", ""),
    };
    let signature = compute_web_terminal_hmac_signature(
        secret,
        WebTerminalHmacEnvelope {
            timestamp: &timestamp,
            nonce: &nonce,
            session_id: &request.session_id,
            host: &request.host,
            port: request.port,
            principal: &request.principal,
            auth_mode,
            service_slug: &request.service_slug,
            auth_material,
        },
    );
    NodeRequestSignature {
        destination_signature: None,
        timestamp,
        nonce,
        signature,
    }
}

impl NodeWsManager {
    fn handle_stream_send_result(
        result: Result<(), mpsc::error::TrySendError<StreamChunk>>,
        node_id: &str,
        request_id: &str,
        chunk_kind: &'static str,
    ) -> bool {
        match result {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    node_id = %node_id,
                    request_id = %request_id,
                    chunk_kind,
                    capacity = STREAM_BUFFER_CAPACITY,
                    "Dropping node proxy stream due to full receive buffer"
                );
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    pub fn new(proxy_timeout_secs: u64, max_connections: usize) -> Self {
        Self {
            connections: DashMap::new(),
            connection_setup_locks: std::sync::Mutex::new(std::collections::HashMap::new()),
            proxy_timeout_secs,
            max_connections,
            connection_reservations: AtomicUsize::new(0),
            pending_handshakes: Arc::new(tokio::sync::Semaphore::new(32)),
            cancelled_proxy_requests: DashMap::new(),
            cluster_dispatch: std::sync::OnceLock::new(),
        }
    }

    pub fn attach_cluster_dispatch(
        &self,
        dispatch: std::sync::Weak<crate::services::node_dispatch::NodeDispatch>,
    ) {
        let _ = self.cluster_dispatch.set(dispatch);
    }

    pub fn try_reserve_handshake(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.pending_handshakes.clone().try_acquire_owned().ok()
    }

    /// Authenticated sockets that hold an established connection slot.
    pub fn total_connection_count(&self) -> usize {
        self.connection_reservations.load(Ordering::Acquire)
    }

    /// Maximum allowed concurrent connections.
    pub fn max_connections(&self) -> usize {
        self.max_connections
    }

    /// Reserve an established slot after authentication succeeds.
    pub fn try_reserve_connection(self: &Arc<Self>) -> Option<NodeConnectionReservation> {
        let mut current = self.connection_reservations.load(Ordering::Acquire);
        loop {
            if current >= self.max_connections {
                return None;
            }
            match self.connection_reservations.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(NodeConnectionReservation {
                        manager: Arc::clone(self),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) async fn lock_connection_setup(
        &self,
        node_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self
                .connection_setup_locks
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            locks.retain(|_, lock| lock.strong_count() > 0);
            let entry = locks.entry(node_id.to_string()).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                *entry = Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }

    /// Register a new WebSocket connection with a pre-created sender.
    /// Returns the pending request map for the WS reader task to deliver responses.
    #[cfg(test)]
    pub(crate) fn register_connection(
        &self,
        node_id: &str,
        tx: mpsc::Sender<NodeOutboundMessage>,
    ) -> Arc<DashMap<String, PendingRequest>> {
        self.register_connection_with_id(node_id, uuid::Uuid::new_v4().to_string(), tx)
            .0
    }

    #[cfg(test)]
    pub(crate) fn register_connection_with_id(
        &self,
        node_id: &str,
        connection_id: String,
        tx: mpsc::Sender<NodeOutboundMessage>,
    ) -> NodeConnectionRegistration {
        self.register_negotiated_connection(node_id, connection_id, tx, false)
    }

    pub(crate) fn register_negotiated_connection(
        &self,
        node_id: &str,
        connection_id: String,
        tx: mpsc::Sender<NodeOutboundMessage>,
        destination_binding_v1: bool,
    ) -> NodeConnectionRegistration {
        let (close_tx, close_rx) = tokio::sync::watch::channel(None);
        let pending = Arc::new(DashMap::new());
        let ssh_tunnels = Arc::new(DashMap::new());
        let web_terminals = Arc::new(DashMap::new());
        let ssh_exec_requests = Arc::new(DashMap::new());
        let ssh_node_exec_streams = Arc::new(DashMap::new());
        let ws_proxies = Arc::new(DashMap::new());
        let return_pending = pending.clone();

        let previous = self.connections.insert(
            node_id.to_string(),
            NodeConnection {
                destination_binding_v1,
                desktop_streams: DashMap::new(),
                connection_id,
                tx,
                close_tx,
                pending,
                proxy_dispatch_gate: Arc::new(std::sync::Mutex::new(())),
                ssh_tunnels,
                web_terminals,
                ssh_exec_requests,
                machine_requests: Arc::new(DashMap::new()),
                machine_profile: Arc::new(std::sync::Mutex::new(None)),
                ssh_node_exec_streams,
                ws_proxies,
                credential_acks: Arc::new(DashMap::new()),
                capabilities: Arc::new(std::sync::Mutex::new(NodeCapabilitiesFlags::default())),
                capabilities_resolved: Arc::new(AtomicBool::new(false)),
                capability_notify: Arc::new(tokio::sync::Notify::new()),
            },
        );

        if let Some(previous) = previous {
            // Cloned pending maps can outlive the map entry. Explicitly fail
            // them and ask the old writer to close, even if its reader is idle.
            Self::signal_close(&previous, 4007, "Connection replaced");
            Self::clear_connection(&previous);
        }
        (return_pending, close_rx)
    }

    fn signal_close(conn: &NodeConnection, code: u16, reason: &str) {
        conn.close_tx.send_replace(Some(NodeOutboundMessage::Close {
            code,
            reason: reason.to_string(),
        }));
    }

    /// Remove a node's connection (called on WS close).
    /// Drops all pending request senders so receivers get RecvError.
    pub fn unregister_connection(&self, node_id: &str) {
        if let Some((_, conn)) = self.connections.remove(node_id) {
            Self::clear_connection(&conn);
        }
    }

    pub fn unregister_connection_if(&self, node_id: &str, connection_id: &str) -> bool {
        if let Some((_, conn)) = self
            .connections
            .remove_if(node_id, |_, conn| conn.connection_id == connection_id)
        {
            Self::clear_connection(&conn);
            true
        } else {
            false
        }
    }

    fn clear_connection(conn: &NodeConnection) {
        if conn.close_tx.borrow().is_none() {
            Self::signal_close(conn, 1000, "Connection closed");
        }
        conn.pending.clear();
        conn.ssh_tunnels.clear();
        conn.web_terminals.clear();
        conn.ssh_exec_requests.clear();
        conn.machine_requests.clear();
        conn.desktop_streams.clear();
        conn.ssh_node_exec_streams.clear();
        conn.ws_proxies.clear();
        // Dropping the senders makes strict credential writers fail
        // immediately instead of waiting for their full timeout.
        conn.credential_acks.clear();
    }

    /// Force-close a node connection by sending a WebSocket close frame.
    /// Pending requests are dropped before the close is delivered so callers
    /// immediately observe disconnect semantics.
    pub async fn disconnect_connection(&self, node_id: &str, code: u16, reason: &str) -> bool {
        if let Some((_, conn)) = self.connections.remove(node_id) {
            Self::close_connection(&conn, code, reason).await;
            true
        } else {
            false
        }
    }

    pub async fn disconnect_connection_if(
        &self,
        node_id: &str,
        connection_id: &str,
        code: u16,
        reason: &str,
    ) -> bool {
        if let Some((_, conn)) = self
            .connections
            .remove_if(node_id, |_, conn| conn.connection_id == connection_id)
        {
            Self::close_connection(&conn, code, reason).await;
            true
        } else {
            false
        }
    }

    async fn close_connection(conn: &NodeConnection, code: u16, reason: &str) {
        Self::signal_close(conn, code, reason);
        Self::clear_connection(conn);
        let close_msg = NodeOutboundMessage::Close {
            code,
            reason: reason.to_string(),
        };
        match conn.tx.try_send(close_msg.clone()) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    conn.tx.send(close_msg),
                )
                .await;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    pub fn connection_id(&self, node_id: &str) -> Option<String> {
        self.connections
            .get(node_id)
            .map(|connection| connection.connection_id.clone())
    }

    pub fn has_connection(&self, node_id: &str, connection_id: &str) -> bool {
        self.connections
            .get(node_id)
            .is_some_and(|connection| connection.connection_id == connection_id)
    }

    fn connection_for<'a>(
        &'a self,
        node_id: &str,
        expected_connection_id: Option<&str>,
    ) -> AppResult<dashmap::mapref::one::Ref<'a, String, NodeConnection>> {
        let connection = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if expected_connection_id
            .is_some_and(|expected| connection.connection_id.as_str() != expected)
        {
            return Err(AppError::NodeOffline(format!(
                "Node {node_id} connection changed before dispatch"
            )));
        }
        Ok(connection)
    }

    /// Check if a node has an active WebSocket connection.
    pub fn is_connected(&self, node_id: &str) -> bool {
        self.connections.contains_key(node_id)
    }

    /// Return the live WebSocket dispatch state known to this backend instance.
    pub fn session_info(&self, node_id: &str) -> NodeSessionInfo {
        let Some(conn) = self.connections.get(node_id) else {
            return NodeSessionInfo::disconnected();
        };
        let capabilities = conn
            .capabilities
            .lock()
            .map(|flags| *flags)
            .unwrap_or_default();
        NodeSessionInfo {
            is_connected: true,
            capabilities_resolved: conn.capabilities_resolved.load(Ordering::Acquire),
            capabilities,
        }
    }

    pub async fn cluster_session_info(&self, node_id: &str) -> NodeSessionInfo {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            return dispatch.session_info(node_id).await;
        }
        self.session_info(node_id)
    }

    pub async fn await_cluster_capability_resolution(
        &self,
        node_id: &str,
        timeout: std::time::Duration,
    ) {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch.await_capability_resolution(node_id, timeout).await;
        } else {
            self.await_capability_resolution(node_id, timeout).await;
        }
    }

    /// Preflight before billing/durable dispatch markers. The owner checks the
    /// live connection again when sending, so a reconnect cannot bypass the gate.
    pub async fn require_http_signature_v2(
        &self,
        node_id: &str,
        signing_enabled: bool,
    ) -> AppResult<()> {
        self.await_cluster_capability_resolution(node_id, std::time::Duration::from_millis(500))
            .await;
        if !signing_enabled
            || !self
                .cluster_session_info(node_id)
                .await
                .capabilities
                .http_signature_v2
        {
            return Err(AppError::NodeHttpSignatureUnsupported);
        }
        Ok(())
    }

    /// Send a proxy request to a node and wait for the response.
    /// If `signing_secret` is provided, the request is HMAC-signed.
    /// Returns either a complete response or a streaming channel.
    #[cfg(test)]
    pub(crate) async fn send_proxy_request(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        signing_secret: Option<&[u8]>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> AppResult<ProxyResponseType> {
        self.send_proxy_request_classified(node_id, request, signing_secret, _billing_egress_permit)
            .await
            .map_err(|failure| failure.error)
    }

    pub(crate) async fn send_proxy_request_classified(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        signing_secret: Option<&[u8]>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            return dispatch
                .send_proxy_request_classified(
                    node_id,
                    request,
                    signing_secret,
                    _billing_egress_permit,
                )
                .await;
        }
        let signature = signing_secret.map(|secret| sign_proxy_request(secret, &request));
        self.send_proxy_request_classified_prepared(
            node_id,
            request,
            signature,
            None,
            _billing_egress_permit,
        )
        .await
    }

    pub(crate) async fn send_proxy_request_classified_prepared(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        self.send_proxy_request_classified_prepared_guarded(
            node_id,
            request,
            prepared_signature,
            expected_connection_id,
            _billing_egress_permit,
            None,
        )
        .await
    }

    pub(crate) async fn send_proxy_request_classified_prepared_guarded(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
        guard: Option<&super::assistant_service_execution::HttpEgressGuard<'_>>,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        let mut operation = crate::turn_trace::Operation::start(
            crate::turn_trace::TurnContext::current(),
            crate::turn_trace::Stage::NodeHeaders,
        );
        let result: Result<ProxyResponseType, NodeProxyFailure> = async {
            let request_body_len = request.body.as_ref().map_or(0, Vec::len);
            if request.target_id.is_some() || request_body_len > LEGACY_NODE_PROXY_MAX_BODY_SIZE {
                self.await_capability_resolution(node_id, std::time::Duration::from_millis(500))
                    .await;
            }
            let conn = self
                .connection_for(node_id, expected_connection_id)
                .map_err(NodeProxyFailure::before_dispatch)?;
            if request.target_id.is_some() {
                let capable = conn
                    .capabilities
                    .lock()
                    .is_ok_and(|caps| caps.http_signature_v2);
                if !capable || prepared_signature.is_none() {
                    return Err(NodeProxyFailure::before_dispatch(
                        AppError::NodeHttpSignatureUnsupported,
                    ));
                }
                if super::destination_routing::normalize_origin(&request.base_url)
                    .as_ref()
                    .ok()
                    != Some(&request.base_url)
                {
                    return Err(NodeProxyFailure::before_dispatch(
                        AppError::ValidationError(
                            "Target-selected node request requires an exact normalized origin"
                                .into(),
                        ),
                    ));
                }
            }
            let bound = conn.destination_binding_v1 && request.target_id.is_none();
            let signature_version = if bound {
                Some(3)
            } else {
                request.target_id.as_ref().map(|_| 2)
            };
            let prepared_signature = select_destination_signature(prepared_signature, bound)?;
            let node_body_limit = conn
                .capabilities
                .lock()
                .ok()
                .and_then(|capabilities| capabilities.proxy_max_body_size)
                .unwrap_or(LEGACY_NODE_PROXY_MAX_BODY_SIZE);
            if request_body_len > node_body_limit {
                return Err(NodeProxyFailure::before_dispatch(
                    AppError::RequestBodyTooLarge {
                        max_bytes: node_body_limit,
                        context: "Node proxy".to_string(),
                    },
                ));
            }
            let request_id = request.request_id.clone();
            let dispatch_gate = conn.proxy_dispatch_gate.clone();
            // Build headers as JSON object
            let headers_map: serde_json::Map<String, serde_json::Value> = request
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();

            let body_b64 = request.body.map(|b| {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.encode(b)
            });

            let (timestamp, nonce, signature) = prepared_signature
                .map(|prepared| {
                    (
                        Some(prepared.timestamp),
                        Some(prepared.nonce),
                        Some(prepared.signature),
                    )
                })
                .unwrap_or((None, None, None));

            // Build WS message
            let ws_msg = WsProxyRequest {
                signature_version,
                target_id: request.target_id,
                msg_type: "proxy_request",
                request_id: request_id.clone(),
                service_id: request.service_id,
                service_slug: request.service_slug,
                base_url: request.base_url,
                method: request.method,
                path: request.path,
                query: request.query,
                headers: SecretJson(serde_json::Value::Object(headers_map)),
                body: body_b64,
                timestamp,
                nonce,
                signature,
            };

            let msg_json = crate::crypto::secret_json::to_secret_string(&ws_msg).map_err(|e| {
                NodeProxyFailure::before_dispatch(AppError::Internal(format!(
                    "Failed to serialize proxy request: {e}"
                )))
            })?;
            drop(ws_msg);

            // All request encoding/capability checks precede the fixed transfer's
            // durable wire CAS. Never hold the synchronous cancellation lock
            // across its database/authority awaits.
            let connection_id = conn.connection_id.clone();
            drop(conn);
            #[cfg(test)]
            tests::before_proxy_wire()
                .await
                .map_err(NodeProxyFailure::before_dispatch)?;
            if let Some(guard) = guard {
                guard
                    .begin_zoho_lark_dispatch()
                    .await
                    .map_err(NodeProxyFailure::before_dispatch)?;
            }
            let conn = self
                .connection_for(node_id, Some(&connection_id))
                .map_err(NodeProxyFailure::before_dispatch)?;
            let _dispatch_guard = dispatch_gate.lock().map_err(|_| {
                NodeProxyFailure::before_dispatch(AppError::Internal(
                    "Node dispatch gate unavailable".into(),
                ))
            })?;
            if self.take_proxy_cancellation(node_id, &request_id) {
                return Err(NodeProxyFailure::before_dispatch(
                    AppError::ClientDisconnected,
                ));
            }

            // Correlation and enqueue share the cancellation gate. No pending
            // entry or transport cancellation guard exists across the await.
            let (resp_tx, resp_rx) = oneshot::channel();
            conn.pending
                .insert(request_id.clone(), PendingRequest::Awaiting(resp_tx));

            // H4: Use try_send on bounded channel. If the channel is full, the node
            // is not keeping up (slow or malicious) — treat as offline.
            match conn.tx.try_send(NodeOutboundMessage::Text(msg_json)) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    conn.pending.remove(&request_id);
                    return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                        format!("Node {node_id} write buffer full"),
                    )));
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    conn.pending.remove(&request_id);
                    return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                        format!("Node {node_id} connection closed"),
                    )));
                }
            }

            let mut cancellation_guard = PendingProxyGuard::new(&conn, &request_id);
            drop(_dispatch_guard);

            // Drop the connection ref before awaiting
            drop(conn);

            // Wait for response with timeout
            let timeout = std::time::Duration::from_secs(self.proxy_timeout_secs);
            match tokio::time::timeout(timeout, resp_rx).await {
                Ok(Ok(NodeProxyOutcome::Response(response))) => {
                    cancellation_guard.armed = false;
                    Ok(response)
                }
                Ok(Ok(NodeProxyOutcome::DestinationMismatch)) => Err(
                    NodeProxyFailure::before_dispatch(AppError::NodeCredentialDestinationMismatch),
                ),
                Ok(Ok(NodeProxyOutcome::RetryableFailure { message, reason })) => {
                    let error = map_retryable_node_failure(message, reason.as_deref());
                    if matches!(error, AppError::NodeCredentialMissing(_)) {
                        // The node resolves its local credential before building or
                        // sending the downstream request, so this reason proves the
                        // mutation never crossed the downstream dispatch boundary.
                        Err(NodeProxyFailure::before_dispatch(error))
                    } else {
                        Err(NodeProxyFailure::after_dispatch(error))
                    }
                }
                Ok(Err(_)) => Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} disconnected during request"),
                ))),
                Err(_) => {
                    // The guard removes pending and sends cancellation to the node.
                    Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout))
                }
            }
        }
        .await;
        operation.finish(
            if result.is_ok() {
                crate::turn_trace::Outcome::Completed
            } else {
                crate::turn_trace::Outcome::Failed
            },
            None,
            None,
        );
        result
    }

    /// Signed opening metadata followed by bounded binary upload frames. Unlike
    /// buffered requests, a dispatched upload is never replayed on a fallback.
    pub(crate) async fn proxy_upload(
        self: &Arc<Self>,
        request: nyxid_machine::Request<nyxid_service_adapters::secret_json::WireJson>,
        body: axum::body::Body,
        expected_connection_id: Option<&str>,
    ) -> Result<ProxyResponseType, NodeProxyFailure> {
        let mut operation = crate::turn_trace::Operation::start(
            crate::turn_trace::TurnContext::current(),
            crate::turn_trace::Stage::NodeHeaders,
        );
        let result: Result<ProxyResponseType, NodeProxyFailure> = async {
        use futures::StreamExt;
        let header_timeout = if request.operation == nyxid_machine::Operation::ProxyUpload
            && request.parameters.0["git"] == true
        {
            nyxid_machine::GIT_UPLOAD_TIMEOUT_SECS
        } else {
            self.proxy_timeout_secs
        };
        let node_id = request.node_id.clone();
        let request_id = request.request_id.clone();
        let id = uuid::Uuid::parse_str(&request_id).map_err(|_| {
            NodeProxyFailure::before_dispatch(AppError::ValidationError("Invalid upload ID".into()))
        })?;
        let conn = self
            .connection_for(&node_id, expected_connection_id)
            .map_err(NodeProxyFailure::before_dispatch)?;
        if !conn.capabilities.lock().is_ok_and(|c| c.proxy_upload_v1) {
            return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                "Upgrade the credential node to stream machine uploads".into(),
            )));
        }
        if matches!(
            request.operation,
            nyxid_machine::Operation::SaveAttachment | nyxid_machine::Operation::ShareFile | nyxid_machine::Operation::GuestHandoff
        ) && !conn.machine_profile.lock().is_ok_and(|p| {
            p.as_ref().is_some_and(|p| {
                request.operation.allowed(p) && (request.version == 1 || p.authority_v2())
            })
        }) {
            return Err(NodeProxyFailure::before_dispatch(
                AppError::MachineCapabilityDisabled,
            ));
        }
        let mut value = SecretJson(serde_json::to_value(&request).map_err(|_| {
            NodeProxyFailure::before_dispatch(AppError::Internal(
                "Upload metadata encoding failed".into(),
            ))
        })?);
        value["type"] = serde_json::json!(if value["version"] == 2 {
            "proxy_upload_v2"
        } else {
            "proxy_upload"
        });
        let opening = crate::crypto::secret_json::to_secret_string(&value).map_err(|_| {
            NodeProxyFailure::before_dispatch(AppError::Internal(
                "Upload metadata encoding failed".into(),
            ))
        })?;
        let (response_tx, response_rx) = oneshot::channel();
        conn.pending
            .insert(request_id.clone(), PendingRequest::Awaiting(response_tx));
        let sender = conn.tx.clone();
        if sender
            .try_send(NodeOutboundMessage::Text(opening))
            .is_err()
        {
            conn.pending.remove(&request_id);
            return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                "Node upload write buffer unavailable".into(),
            )));
        }
        drop(conn);
        let task = crate::services::shutdown::process().spawn(async move {
            let mut stream = body.into_data_stream();
            let mut sequence = 0;
            let mut aborted = false;
            while let Some(chunk) = stream.next().await {
                let Ok(bytes) = chunk else {
                    aborted = true;
                    break;
                };
                for bytes in bytes.chunks(nyxid_machine::STREAM_CHUNK_BYTES) {
                    let frame = nyxid_machine::binary::Frame {
                        kind: nyxid_machine::binary::Kind::ProxyUpload,
                        id,
                        sequence,
                        end: false,
                        bytes,
                    }
                    .encode();
                    let Ok(frame) = frame else {
                        return;
                    };
                    if sender
                        .send(NodeOutboundMessage::Binary(frame))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    sequence += 1;
                }
            }
            if let Ok(frame) = (nyxid_machine::binary::Frame {
                kind: if aborted {
                    nyxid_machine::binary::Kind::ProxyUploadAbort
                } else {
                    nyxid_machine::binary::Kind::ProxyUpload
                },
                id,
                sequence,
                end: true,
                bytes: &[],
            })
            .encode()
            {
                let _ = sender.send(NodeOutboundMessage::Binary(frame)).await;
            }
        });
        let guard = ProxyUploadTask {
            manager: self.clone(),
            node_id,
            request_id,
            task,
        };
        let outcome =
            tokio::time::timeout(std::time::Duration::from_secs(header_timeout), response_rx).await;
        match outcome {
            Ok(Ok(NodeProxyOutcome::Response(ProxyResponseType::Streaming(mut source)))) => {
                let (sender, receiver) = mpsc::channel(16);
                crate::services::shutdown::process().spawn(async move {
                    let _guard = guard;
                    loop {
                        tokio::select! {
                            _=sender.closed()=>break,
                            chunk=source.recv()=>{let Some(chunk)=chunk else{break;};let done=matches!(chunk,StreamChunk::End|StreamChunk::Error(_));if sender.send(chunk).await.is_err() || done {break;}}
                        }
                    }
                });
                Ok(ProxyResponseType::Streaming(receiver.into()))
            }
            Ok(Ok(NodeProxyOutcome::Response(response))) => Ok(response),
            Ok(Ok(NodeProxyOutcome::DestinationMismatch)) => Err(NodeProxyFailure::before_dispatch(AppError::NodeCredentialDestinationMismatch)),
            Ok(Ok(NodeProxyOutcome::RetryableFailure { message, reason })) => {
                Err(NodeProxyFailure::after_dispatch(
                    map_retryable_node_failure(message, reason.as_deref()),
                ))
            }
            _ => Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout)),
        }

        }.await;
        operation.finish(
            if result.is_ok() {
                crate::turn_trace::Outcome::Completed
            } else {
                crate::turn_trace::Outcome::Failed
            },
            None,
            None,
        );
        result
    }

    /// Open an SSH tunnel on a connected node and await the open acknowledgement.
    #[cfg(test)]
    pub(crate) async fn open_ssh_tunnel(
        &self,
        node_id: &str,
        request: NodeSshTunnelRequest,
        signing_secret: Option<&[u8]>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> AppResult<mpsc::Receiver<SshTunnelChunk>> {
        let signature = signing_secret.map(|secret| sign_ssh_tunnel_request(secret, &request));
        self.open_ssh_tunnel_prepared(node_id, request, signature, None, _billing_egress_permit)
            .await
            .map_err(|failure| failure.error)
    }

    pub(crate) async fn open_ssh_tunnel_prepared(
        &self,
        node_id: &str,
        request: NodeSshTunnelRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<mpsc::Receiver<SshTunnelChunk>, NodeProxyFailure> {
        let conn = self
            .connection_for(node_id, expected_connection_id)
            .map_err(NodeProxyFailure::before_dispatch)?;
        let session_id = request.session_id.clone();
        let (ready_tx, ready_rx) = oneshot::channel();
        conn.ssh_tunnels
            .insert(session_id.clone(), PendingSshTunnel::Awaiting(ready_tx));

        let (timestamp, nonce, signature) = prepared_signature
            .map(|prepared| {
                (
                    Some(prepared.timestamp),
                    Some(prepared.nonce),
                    Some(prepared.signature),
                )
            })
            .unwrap_or((None, None, None));

        let msg = crate::crypto::secret_json::to_secret_string(&WsSshTunnelOpen {
            msg_type: "ssh_tunnel_open",
            session_id: request.session_id,
            service_id: request.service_id,
            host: request.host,
            port: request.port,
            timestamp,
            nonce,
            signature,
        })
        .map_err(|e| {
            conn.ssh_tunnels.remove(&session_id);
            AppError::Internal(format!("Failed to serialize SSH tunnel open request: {e}"))
        })
        .map_err(NodeProxyFailure::before_dispatch)?;

        match conn.tx.try_send(NodeOutboundMessage::Text(msg)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                conn.ssh_tunnels.remove(&session_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} write buffer full"),
                )));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                conn.ssh_tunnels.remove(&session_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} connection closed"),
                )));
            }
        }

        drop(conn);

        let timeout = std::time::Duration::from_secs(self.proxy_timeout_secs);
        match tokio::time::timeout(timeout, ready_rx).await {
            Ok(Ok(result)) => result.map_err(NodeProxyFailure::after_dispatch),
            Ok(Err(_)) => Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                format!("Node {node_id} disconnected during SSH tunnel open"),
            ))),
            Err(_) => {
                if let Some(conn) = self.connections.get(node_id) {
                    conn.ssh_tunnels.remove(&session_id);
                }
                Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout))
            }
        }
    }

    /// Forward SSH bytes to an active node tunnel session.
    pub fn send_ssh_tunnel_data(
        &self,
        node_id: &str,
        session_id: &str,
        data: &[u8],
    ) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.ssh_tunnels.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "SSH tunnel session {session_id} is not active"
            )));
        }

        let msg = crate::crypto::secret_json::to_secret_string(&WsSshTunnelData {
            msg_type: "ssh_tunnel_data",
            session_id: session_id.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(data),
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize SSH tunnel data: {e}")))?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        Ok(())
    }

    /// Request closure of an active node SSH tunnel.
    pub fn close_ssh_tunnel(&self, node_id: &str, session_id: &str) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.ssh_tunnels.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "SSH tunnel session {session_id} is not active"
            )));
        }
        let msg = crate::crypto::secret_json::to_secret_string(&WsSshTunnelClose {
            msg_type: "ssh_tunnel_close",
            session_id: session_id.to_string(),
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize SSH tunnel close: {e}")))?;
        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;
        conn.ssh_tunnels.remove(session_id);
        Ok(())
    }

    /// Send a heartbeat ping to a node. Non-blocking.
    pub fn send_heartbeat_ping(&self, node_id: &str) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;

        let ping = WsHeartbeatPing {
            msg_type: "heartbeat_ping",
            timestamp: chrono::Utc::now().to_rfc3339(),
        };

        let msg = crate::crypto::secret_json::to_secret_string(&ping)
            .map_err(|e| AppError::Internal(format!("Failed to serialize heartbeat: {e}")))?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        Ok(())
    }

    /// Push a credential update to a connected node. Fire-and-forget.
    /// Returns Ok(()) if the message was queued, Err if node is not connected.
    pub fn send_credential_update(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
    ) -> AppResult<()> {
        self.send_credential_update_for(node_id, params, None)
    }

    pub(crate) fn send_credential_update_if(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        connection_id: &str,
    ) -> AppResult<()> {
        self.send_credential_update_for(node_id, params, Some(connection_id))
    }

    fn send_credential_update_for(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        expected_connection_id: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.connection_for(node_id, expected_connection_id)?;

        if params.injection_method == "target_url"
            && !conn
                .capabilities
                .lock()
                .is_ok_and(|c| c.credential_target_update_v1 && c.credential_ack_correlation)
        {
            return Err(AppError::BadRequest(
                "Node does not support metadata-only target updates; upgrade the node agent".into(),
            ));
        }
        let msg = WsCredentialUpdate {
            version: params.version.clone(),
            msg_type: "credential_update",
            request_id: None,
            service_slug: params.service_slug.clone(),
            injection_method: params.injection_method.clone(),
            header_name: params.header_name.clone(),
            header_value: params.header_value.clone(),
            param_name: params.param_name.clone(),
            param_value: params.param_value.clone(),
            target_url: params.target_url.clone(),
            target_revision: params.target_revision,
        };

        let json = crate::crypto::secret_json::to_secret_string(&msg).map_err(|e| {
            AppError::Internal(format!("Failed to serialize credential_update: {e}"))
        })?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(json))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        tracing::info!(
            node_id = %node_id,
            service_slug = %params.service_slug,
            "Pushed credential update to node"
        );

        Ok(())
    }

    pub async fn send_credential_update_clustered(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch.send_credential_update(node_id, params).await
        } else {
            self.send_credential_update(node_id, params)
        }
    }

    /// Send a `credential_remove` frame to the node so it drops any
    /// locally-stored credential + target_url for the given service
    /// slug. Used when a `UserService`'s `node_id` changes so the prior
    /// node stops holding the secret.
    pub fn send_credential_remove(&self, node_id: &str, service_slug: &str) -> AppResult<()> {
        self.send_credential_remove_for(node_id, service_slug, None, None)
    }

    pub(crate) fn send_credential_remove_if(
        &self,
        node_id: &str,
        service_slug: &str,
        connection_id: &str,
        version: Option<&CredentialVersion>,
    ) -> AppResult<()> {
        self.send_credential_remove_for(node_id, service_slug, Some(connection_id), version)
    }

    fn send_credential_remove_for(
        &self,
        node_id: &str,
        service_slug: &str,
        expected_connection_id: Option<&str>,
        version: Option<&CredentialVersion>,
    ) -> AppResult<()> {
        let conn = self.connection_for(node_id, expected_connection_id)?;

        let msg = WsCredentialRemove {
            version: version.cloned(),
            msg_type: "credential_remove",
            request_id: None,
            service_slug: service_slug.to_string(),
        };
        let json = crate::crypto::secret_json::to_secret_string(&msg).map_err(|e| {
            AppError::Internal(format!("Failed to serialize credential_remove: {e}"))
        })?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(json))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        tracing::info!(
            node_id = %node_id,
            service_slug = %service_slug,
            "Sent credential_remove to node"
        );

        Ok(())
    }

    pub async fn send_credential_remove_clustered(
        &self,
        node_id: &str,
        service_slug: &str,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch.send_credential_remove(node_id, service_slug).await
        } else {
            self.send_credential_remove(node_id, service_slug)
        }
    }

    /// Notify a connected node that pending credential metadata is available.
    /// The node pulls details through the node-agent HTTP endpoint; this frame
    /// intentionally carries no secret material and no semi-sensitive metadata.
    pub fn send_pending_credentials_available(&self, node_id: &str) -> AppResult<()> {
        self.send_pending_credentials_available_for(node_id, None)
    }

    pub(crate) fn send_pending_credentials_available_if(
        &self,
        node_id: &str,
        connection_id: &str,
    ) -> AppResult<()> {
        self.send_pending_credentials_available_for(node_id, Some(connection_id))
    }

    fn send_pending_credentials_available_for(
        &self,
        node_id: &str,
        expected_connection_id: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.connection_for(node_id, expected_connection_id)?;

        let msg = WsPendingCredentialsAvailable {
            msg_type: "pending_credentials_available",
        };
        let json = crate::crypto::secret_json::to_secret_string(&msg).map_err(|e| {
            AppError::Internal(format!(
                "Failed to serialize pending_credentials_available: {e}"
            ))
        })?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(json))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        tracing::info!(
            node_id = %node_id,
            "Sent pending_credentials_available to node"
        );

        Ok(())
    }

    pub async fn send_pending_credentials_available_clustered(
        &self,
        node_id: &str,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch.send_pending_credentials_available(node_id).await
        } else {
            self.send_pending_credentials_available(node_id)
        }
    }

    pub fn send_pending_credential_ciphertext(
        &self,
        node_id: &str,
        params: &PendingCredentialCiphertextParams<'_>,
    ) -> AppResult<()> {
        self.send_pending_credential_ciphertext_for(node_id, params, None)
    }

    pub(crate) fn send_pending_credential_ciphertext_if(
        &self,
        node_id: &str,
        params: &PendingCredentialCiphertextParams<'_>,
        connection_id: &str,
    ) -> AppResult<()> {
        self.send_pending_credential_ciphertext_for(node_id, params, Some(connection_id))
    }

    fn send_pending_credential_ciphertext_for(
        &self,
        node_id: &str,
        params: &PendingCredentialCiphertextParams<'_>,
        expected_connection_id: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.connection_for(node_id, expected_connection_id)?;

        let msg = WsPendingCredentialCiphertext {
            msg_type: "pending_credential_ciphertext",
            pending_id: params.pending_id,
            version: params.version,
            admin_pubkey: params.admin_pubkey,
            nonce: params.nonce,
            ciphertext: params.ciphertext,
        };
        let json = crate::crypto::secret_json::to_secret_string(&msg).map_err(|e| {
            AppError::Internal(format!(
                "Failed to serialize pending_credential_ciphertext: {e}"
            ))
        })?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(json))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        tracing::info!(
            node_id = %node_id,
            pending_id = %params.pending_id,
            "Sent pending_credential_ciphertext to node"
        );

        Ok(())
    }

    pub async fn send_pending_credential_ciphertext_clustered(
        &self,
        node_id: &str,
        params: &PendingCredentialCiphertextParams<'_>,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch
                .send_pending_credential_ciphertext(node_id, params)
                .await
                .map_err(|failure| failure.error)
        } else {
            self.send_pending_credential_ciphertext(node_id, params)
        }
    }

    /// Strict-wait variant of `send_credential_update`: generates a
    /// `request_id`, registers a pending oneshot waiter, sends the
    /// frame, then awaits the node's `credential_update_ack` with a
    /// timeout. Returns `Ok(())` only when the node acknowledged a
    /// successful apply. Timeout or negative ack returns an error so
    /// the caller can abort the surrounding transaction. Callers that
    /// don't need strict semantics keep using `send_credential_update`.
    pub async fn send_credential_update_and_wait(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        timeout: std::time::Duration,
    ) -> AppResult<()> {
        self.send_credential_update_and_wait_for(node_id, params, timeout, None)
            .await
    }

    pub(crate) async fn send_credential_update_and_wait_if(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        timeout: std::time::Duration,
        connection_id: &str,
    ) -> AppResult<()> {
        self.send_credential_update_and_wait_for(node_id, params, timeout, Some(connection_id))
            .await
    }

    async fn send_credential_update_and_wait_for(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        timeout: std::time::Duration,
        expected_connection_id: Option<&str>,
    ) -> AppResult<()> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx_ack, rx_ack) = oneshot::channel::<CredentialAckOutcome>();
        let conn = self.connection_for(node_id, expected_connection_id)?;
        if params.injection_method == "target_url"
            && !conn
                .capabilities
                .lock()
                .is_ok_and(|c| c.credential_target_update_v1 && c.credential_ack_correlation)
        {
            return Err(AppError::BadRequest(
                "Node does not support metadata-only target updates; upgrade the node agent".into(),
            ));
        }
        conn.credential_acks.insert(request_id.clone(), tx_ack);
        let msg = WsCredentialUpdate {
            version: params.version.clone(),
            msg_type: "credential_update",
            request_id: Some(request_id.clone()),
            service_slug: params.service_slug.clone(),
            injection_method: params.injection_method.clone(),
            header_name: params.header_name.clone(),
            header_value: params.header_value.clone(),
            param_name: params.param_name.clone(),
            param_value: params.param_value.clone(),
            target_url: params.target_url.clone(),
            target_revision: params.target_revision,
        };
        let json = crate::crypto::secret_json::to_secret_string(&msg).map_err(|e| {
            conn.credential_acks.remove(&request_id);
            AppError::Internal(format!("Failed to serialize credential_update: {e}"))
        })?;
        if conn.tx.try_send(NodeOutboundMessage::Text(json)).is_err() {
            conn.credential_acks.remove(&request_id);
            return Err(AppError::NodeOffline(format!(
                "Node {node_id} connection closed or buffer full"
            )));
        }
        let acks_ref = conn.credential_acks.clone();
        drop(conn); // release DashMap ref before awaiting

        match tokio::time::timeout(timeout, rx_ack).await {
            Ok(Ok(CredentialAckOutcome::Ok)) => Ok(()),
            Ok(Ok(CredentialAckOutcome::Versioned(held))) => held.confirms(params.version.as_ref()),
            Ok(Ok(CredentialAckOutcome::Err(msg))) => {
                // A negative ack means the node's keyring / local
                // config write failed — the request body was already
                // validated, so surfacing this as 400 would mislead
                // callers into treating it as a client-side error
                // and could stop automation from retrying. Map to
                // `NodeOffline` so it lands in the node-failure class
                // (5xx-shaped) alongside disconnect / timeout
                // outcomes (thirty-first-round Codex P2).
                Err(AppError::NodeOffline(format!(
                    "Node rejected credential update: {msg}"
                )))
            }
            Ok(Err(_)) => {
                acks_ref.remove(&request_id);
                Err(AppError::NodeOffline(format!(
                    "Node {node_id} dropped before acknowledging credential update"
                )))
            }
            Err(_) => {
                acks_ref.remove(&request_id);
                // Timeout with no matching ack. Return an error so the
                // caller (the `PUT /keys` handler) aborts before
                // committing routing/auth mutations. This is the
                // correct safety property: without a confirmed apply,
                // committing the DB side leaves server and node out of
                // sync (twenty-fifth-round Codex P1 walks back the
                // earlier best-effort fallback). CLIs that predate the
                // `request_id` echo need to be upgraded in lockstep —
                // users who hit the timeout see a clear error instead
                // of a silent broken service.
                Err(AppError::NodeOffline(format!(
                    "Timed out waiting for credential_update_ack from node {node_id}"
                )))
            }
        }
    }

    pub async fn send_credential_update_and_wait_clustered(
        &self,
        node_id: &str,
        params: &CredentialUpdateParams,
        timeout: std::time::Duration,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch
                .send_credential_update_and_wait(node_id, params, timeout)
                .await
        } else {
            self.send_credential_update_and_wait(node_id, params, timeout)
                .await
        }
    }

    /// Strict-wait variant of `send_credential_remove`. Same semantics
    /// as `send_credential_update_and_wait`: returns `Ok(())` only after
    /// the node's `credential_update_ack` echoes back with status=ok.
    pub async fn send_credential_remove_and_wait(
        &self,
        node_id: &str,
        service_slug: &str,
        timeout: std::time::Duration,
    ) -> AppResult<()> {
        self.send_credential_remove_and_wait_for(node_id, service_slug, timeout, None, None)
            .await
    }

    pub(crate) async fn send_credential_remove_and_wait_if(
        &self,
        node_id: &str,
        service_slug: &str,
        timeout: std::time::Duration,
        connection_id: &str,
        version: Option<&CredentialVersion>,
    ) -> AppResult<()> {
        self.send_credential_remove_and_wait_for(
            node_id,
            service_slug,
            timeout,
            Some(connection_id),
            version,
        )
        .await
    }

    async fn send_credential_remove_and_wait_for(
        &self,
        node_id: &str,
        service_slug: &str,
        timeout: std::time::Duration,
        expected_connection_id: Option<&str>,
        version: Option<&CredentialVersion>,
    ) -> AppResult<()> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx_ack, rx_ack) = oneshot::channel::<CredentialAckOutcome>();
        let conn = self.connection_for(node_id, expected_connection_id)?;
        conn.credential_acks.insert(request_id.clone(), tx_ack);

        let msg = WsCredentialRemove {
            version: version.cloned(),
            msg_type: "credential_remove",
            request_id: Some(request_id.clone()),
            service_slug: service_slug.to_string(),
        };
        let json = crate::crypto::secret_json::to_secret_string(&msg).map_err(|e| {
            conn.credential_acks.remove(&request_id);
            AppError::Internal(format!("Failed to serialize credential_remove: {e}"))
        })?;
        if conn.tx.try_send(NodeOutboundMessage::Text(json)).is_err() {
            conn.credential_acks.remove(&request_id);
            return Err(AppError::NodeOffline(format!(
                "Node {node_id} connection closed or buffer full"
            )));
        }
        let acks_ref = conn.credential_acks.clone();
        drop(conn);

        match tokio::time::timeout(timeout, rx_ack).await {
            Ok(Ok(CredentialAckOutcome::Ok)) => Ok(()),
            Ok(Ok(CredentialAckOutcome::Versioned(held))) => held.confirms(version),
            Ok(Ok(CredentialAckOutcome::Err(msg))) => Err(AppError::NodeOffline(format!(
                "Node rejected credential remove: {msg}"
            ))),
            Ok(Err(_)) => {
                acks_ref.remove(&request_id);
                Err(AppError::NodeOffline(format!(
                    "Node {node_id} dropped before acknowledging credential remove"
                )))
            }
            Err(_) => {
                acks_ref.remove(&request_id);
                // Timeout with no matching ack. Return an error so the
                // caller (the `PUT /keys` handler) aborts before
                // committing routing/auth mutations. This is the
                // correct safety property: without a confirmed apply,
                // committing the DB side leaves server and node out of
                // sync (twenty-fifth-round Codex P1 walks back the
                // earlier best-effort fallback). CLIs that predate the
                // `request_id` echo need to be upgraded in lockstep —
                // users who hit the timeout see a clear error instead
                // of a silent broken service.
                Err(AppError::NodeOffline(format!(
                    "Timed out waiting for credential_update_ack from node {node_id}"
                )))
            }
        }
    }

    pub async fn send_credential_remove_and_wait_clustered(
        &self,
        node_id: &str,
        service_slug: &str,
        timeout: std::time::Duration,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch
                .send_credential_remove_and_wait(node_id, service_slug, timeout)
                .await
        } else {
            self.send_credential_remove_and_wait(node_id, service_slug, timeout)
                .await
        }
    }

    pub async fn send_credential_remove_versioned_clustered(
        &self,
        node_id: &str,
        slug: &str,
        version: &CredentialVersion,
        timeout: std::time::Duration,
    ) -> AppResult<()> {
        if let Some(dispatch) = self
            .cluster_dispatch
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            dispatch
                .send_credential_remove_versioned(node_id, slug, version, timeout)
                .await
        } else {
            self.send_credential_remove_and_wait_for(node_id, slug, timeout, None, Some(version))
                .await
        }
    }

    /// Record the capabilities advertised by a node in its
    /// `status_update` message. Called by the WS reader task on each
    /// status_update; stays a no-op for nodes that omit the field
    /// (old agents → `None`).
    pub fn record_capabilities(&self, node_id: &str, caps: &NodeCapabilitiesMsg) {
        if let Some(conn) = self.connections.get(node_id) {
            *conn
                .machine_profile
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = caps.machine.clone().filter(|p| p.enabled());
        }
        if let Some(conn) = self.connections.get(node_id)
            && let Ok(mut flags) = conn.capabilities.lock()
        {
            flags.http_signature_v2 = caps.http_signature_v2;
            flags.proxy_upload_v1 = caps.proxy_upload_v1;
            flags.http_cancellation = caps.http_cancellation;
            flags.credential_ack_correlation = caps.credential_ack_correlation;
            flags.credential_target_update_v1 = caps.credential_target_update_v1;
            flags.remote_credential_crypto_v1 = caps.remote_credential_crypto_v1;
            flags.machine_execution_approval_v1 = caps.machine_execution_approval_v1;
            flags.proxy_max_body_size = caps.proxy_max_body_size;
        }
    }

    /// Mark that the node has sent *some* `status_update` — with or
    /// without a `capabilities` field — so strict-push waiters know the
    /// capability state for this connection is now final. Also wakes
    /// any futures blocked on `await_capability_resolution`. Called by
    /// the WS reader task on every `status_update`, so legacy agents
    /// that ship a status_update without capabilities still release
    /// waiters and fall through to the fire-and-forget branch
    /// immediately (twenty-ninth-round Codex P2).
    pub fn mark_status_update_received(&self, node_id: &str) {
        if let Some(conn) = self.connections.get(node_id) {
            let was_unresolved = !conn.capabilities_resolved.swap(true, Ordering::AcqRel);
            if was_unresolved {
                conn.capability_notify.notify_waiters();
            }
        }
    }

    /// Await the first `status_update` for this connection, up to
    /// `timeout`. Returns immediately if capabilities have already
    /// been resolved (including negative — old agent advertised no
    /// capabilities) or if the node is not connected. Used by
    /// `push_credential_to_node_strict` to avoid the reconnect race
    /// where a `PUT /keys` lands in the short window after auth but
    /// before the node's first `status_update`, which would otherwise
    /// wrongly downgrade an upgraded agent to fire-and-forget
    /// delivery (twenty-ninth-round Codex P2).
    pub async fn await_capability_resolution(&self, node_id: &str, timeout: std::time::Duration) {
        let (resolved, notify) = {
            let Some(conn) = self.connections.get(node_id) else {
                return;
            };
            (
                conn.capabilities_resolved.clone(),
                conn.capability_notify.clone(),
            )
        };
        if resolved.load(Ordering::Acquire) {
            return;
        }
        let notified = notify.notified();
        if resolved.load(Ordering::Acquire) {
            return;
        }
        let _ = tokio::time::timeout(timeout, notified).await;
    }

    /// Whether the connected node has advertised support for
    /// `request_id`-correlated `credential_update_ack` messages. Used
    /// by the strict-push caller to decide whether to await an ack or
    /// fall back to fire-and-forget.
    pub fn supports_credential_ack_correlation(&self, node_id: &str) -> bool {
        self.connections
            .get(node_id)
            .and_then(|conn| {
                conn.capabilities
                    .lock()
                    .ok()
                    .map(|f| f.credential_ack_correlation)
            })
            .unwrap_or(false)
    }

    pub fn supports_remote_credential_crypto(&self, node_id: &str) -> bool {
        self.connections
            .get(node_id)
            .and_then(|conn| {
                conn.capabilities
                    .lock()
                    .ok()
                    .map(|f| f.remote_credential_crypto_v1)
            })
            .unwrap_or(false)
    }

    /// Deliver a node's `credential_update_ack` to the pending waiter.
    /// Called by the WS reader task when a `credential_update_ack`
    /// arrives with a recognized `request_id`.
    pub fn deliver_credential_ack(
        &self,
        node_id: &str,
        request_id: &str,
        outcome: CredentialAckOutcome,
    ) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, sender)) = conn.credential_acks.remove(request_id)
        {
            let _ = sender.send(outcome);
        }
    }

    /// Get the IDs of all currently connected nodes.
    pub fn connected_node_ids(&self) -> Vec<String> {
        self.connections
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Idle management sockets do not keep a drain open; their operations do.
    pub fn in_flight_operations(&self) -> usize {
        self.connections
            .iter()
            .map(|connection| {
                connection.pending.len()
                    + connection.ssh_tunnels.len()
                    + connection.web_terminals.len()
                    + connection.ssh_exec_requests.len()
                    + connection.machine_requests.len()
                    + connection.ssh_node_exec_streams.len()
                    + connection.ws_proxies.len()
                    + connection.credential_acks.len()
            })
            .sum()
    }

    pub fn connected_nodes(&self) -> Vec<(String, String)> {
        self.connections
            .iter()
            .map(|entry| (entry.key().clone(), entry.connection_id.clone()))
            .collect()
    }

    /// Deliver a proxy response from a node. Called by the WS reader task.
    pub fn deliver_proxy_response(&self, node_id: &str, response: NodeProxyResponse) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.pending.remove(&response.request_id)
        {
            match pending {
                PendingRequest::Awaiting(sender) => {
                    let _ = sender.send(NodeProxyOutcome::Response(ProxyResponseType::Complete(
                        response,
                    )));
                }
                PendingRequest::Streaming(tx) => {
                    // Unexpected: got a full response for a streaming request.
                    // Deliver as start + data + end.
                    let NodeProxyResponse {
                        request_id,
                        status,
                        headers,
                        body,
                    } = response;
                    if Self::handle_stream_send_result(
                        tx.try_send(StreamChunk::Start { status, headers }),
                        node_id,
                        &request_id,
                        "start",
                    ) && Self::handle_stream_send_result(
                        tx.try_send(StreamChunk::Data(body)),
                        node_id,
                        &request_id,
                        "data",
                    ) {
                        let _ = Self::handle_stream_send_result(
                            tx.try_send(StreamChunk::End),
                            node_id,
                            &request_id,
                            "end",
                        );
                    }
                }
            }
        }
    }

    /// Deliver a proxy error from a node. Called by the WS reader task.
    ///
    /// `reason` carries the optional machine-readable classifier from
    /// the node's `proxy_error.reason` field (e.g. `credential_missing`).
    /// It's propagated through [`NodeProxyOutcome::RetryableFailure`] so
    /// callers can distinguish specific failure classes from the generic
    /// "node offline" bucket.
    pub fn deliver_proxy_error(
        &self,
        node_id: &str,
        request_id: &str,
        error: &str,
        status: u16,
        retryable: bool,
        reason: Option<&str>,
    ) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.pending.remove(request_id)
        {
            match pending {
                PendingRequest::Awaiting(sender) => {
                    let outcome = if reason == Some("node_credential_destination_mismatch") {
                        NodeProxyOutcome::DestinationMismatch
                    } else if retryable {
                        NodeProxyOutcome::RetryableFailure {
                            message: error.to_string(),
                            reason: reason.map(str::to_string),
                        }
                    } else {
                        NodeProxyOutcome::Response(ProxyResponseType::Complete(NodeProxyResponse {
                            request_id: request_id.to_string(),
                            status,
                            headers: vec![],
                            body: serde_json::json!({ "error": error })
                                .to_string()
                                .into_bytes(),
                        }))
                    };
                    let _ = sender.send(outcome);
                }
                PendingRequest::Streaming(tx) => {
                    let _ = Self::handle_stream_send_result(
                        tx.try_send(StreamChunk::Error(error.to_string())),
                        node_id,
                        request_id,
                        "error",
                    );
                }
            }
        }
    }

    /// Handle a proxy_response_start message: upgrade pending from Awaiting to Streaming.
    pub fn deliver_stream_start(
        &self,
        node_id: &str,
        request_id: &str,
        status: u16,
        headers: Vec<(String, String)>,
    ) -> bool {
        let Some(conn) = self.connections.get(node_id) else {
            return false;
        };

        // Remove the Awaiting entry and replace with Streaming
        let Some((_, old_pending)) = conn.pending.remove(request_id) else {
            return false;
        };

        match old_pending {
            PendingRequest::Awaiting(response_tx) => {
                let (stream_tx, stream_rx) = mpsc::channel(STREAM_BUFFER_CAPACITY);
                if !Self::handle_stream_send_result(
                    stream_tx.try_send(StreamChunk::Start { status, headers }),
                    node_id,
                    request_id,
                    "start",
                ) {
                    return false;
                }
                conn.pending
                    .insert(request_id.to_string(), PendingRequest::Streaming(stream_tx));
                response_tx
                    .send(NodeProxyOutcome::Response(ProxyResponseType::Streaming(
                        NodeProxyStream {
                            receiver: stream_rx,
                            _guard: Some(PendingProxyGuard::new(&conn, request_id)),
                        },
                    )))
                    .is_ok()
            }
            PendingRequest::Streaming(tx) => {
                // Already streaming (duplicate start?). Send the start chunk and re-insert.
                if Self::handle_stream_send_result(
                    tx.try_send(StreamChunk::Start { status, headers }),
                    node_id,
                    request_id,
                    "start",
                ) {
                    conn.pending
                        .insert(request_id.to_string(), PendingRequest::Streaming(tx));
                    true
                } else {
                    send_proxy_cancel(&conn.tx, &conn.close_tx, request_id, &conn.capabilities);
                    false
                }
            }
        }
    }

    /// Deliver a streaming chunk to an active stream.
    pub fn deliver_stream_chunk(&self, node_id: &str, request_id: &str, data: Vec<u8>) {
        if let Some(conn) = self.connections.get(node_id) {
            let send_result = {
                let Some(pending) = conn.pending.get(request_id) else {
                    return;
                };
                let PendingRequest::Streaming(tx) = pending.value() else {
                    return;
                };
                tx.try_send(StreamChunk::Data(data))
            };

            match send_result {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        node_id = %node_id,
                        request_id = %request_id,
                        capacity = STREAM_BUFFER_CAPACITY,
                        "Dropping node proxy stream due to full receive buffer"
                    );
                    if conn.pending.remove(request_id).is_some() {
                        send_proxy_cancel(&conn.tx, &conn.close_tx, request_id, &conn.capabilities);
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    if conn.pending.remove(request_id).is_some() {
                        send_proxy_cancel(&conn.tx, &conn.close_tx, request_id, &conn.capabilities);
                    }
                }
            }
        }
    }

    /// Deliver end-of-stream and remove the pending entry.
    pub fn deliver_stream_end(&self, node_id: &str, request_id: &str) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.pending.remove(request_id)
            && let PendingRequest::Streaming(tx) = pending
        {
            let _ = Self::handle_stream_send_result(
                tx.try_send(StreamChunk::End),
                node_id,
                request_id,
                "end",
            );
        }
    }

    pub(crate) fn cancel_proxy_request(&self, node_id: &str, request_id: &str) {
        if let Some(conn) = self.connections.get(node_id)
            && conn.pending.remove(request_id).is_some()
        {
            send_proxy_cancel(&conn.tx, &conn.close_tx, request_id, &conn.capabilities);
        }
    }

    #[cfg(test)]
    pub(crate) fn has_pending_proxy_request(&self, node_id: &str, request_id: &str) -> bool {
        self.connections
            .get(node_id)
            .is_some_and(|connection| connection.pending.contains_key(request_id))
    }

    pub(crate) fn cancel_proxy_request_if(
        &self,
        node_id: &str,
        connection_id: &str,
        request_id: &str,
    ) -> AppResult<()> {
        let connection = self.connection_for(node_id, Some(connection_id))?;
        let dispatch_gate = connection.proxy_dispatch_gate.clone();
        let _dispatch_guard = dispatch_gate.lock().map_err(|_| {
            AppError::Internal("Node proxy dispatch gate is unavailable".to_string())
        })?;
        self.cancelled_proxy_requests.insert(
            proxy_cancellation_key(node_id, request_id),
            std::time::Instant::now()
                + std::time::Duration::from_secs(self.proxy_timeout_secs.saturating_add(5)),
        );
        if connection.pending.remove(request_id).is_some() {
            send_proxy_cancel(
                &connection.tx,
                &connection.close_tx,
                request_id,
                &connection.capabilities,
            );
        }
        Ok(())
    }

    fn take_proxy_cancellation(&self, node_id: &str, request_id: &str) -> bool {
        let now = std::time::Instant::now();
        self.cancelled_proxy_requests
            .retain(|_, expires_at| *expires_at > now);
        self.cancelled_proxy_requests
            .remove(&proxy_cancellation_key(node_id, request_id))
            .is_some()
    }

    pub fn deliver_ssh_tunnel_opened(&self, node_id: &str, session_id: &str) -> bool {
        let Some(conn) = self.connections.get(node_id) else {
            return false;
        };
        let dashmap::mapref::entry::Entry::Occupied(mut session) =
            conn.ssh_tunnels.entry(session_id.to_owned())
        else {
            return false;
        };
        if matches!(session.get(), PendingSshTunnel::Active(_)) {
            return true;
        }
        let (tx, rx) = mpsc::channel(SSH_TUNNEL_BUFFER_CAPACITY);
        let PendingSshTunnel::Awaiting(sender) = session.insert(PendingSshTunnel::Active(tx))
        else {
            unreachable!("session state held under the entry lock");
        };
        if sender.send(Ok(rx)).is_err() {
            session.remove();
            return false;
        }
        true
    }

    pub fn deliver_ssh_tunnel_data(&self, node_id: &str, session_id: &str, data: Vec<u8>) {
        if let Some(conn) = self.connections.get(node_id) {
            let send_result = {
                let Some(pending) = conn.ssh_tunnels.get(session_id) else {
                    return;
                };
                let PendingSshTunnel::Active(tx) = pending.value() else {
                    return;
                };
                tx.try_send(SshTunnelChunk::Data(data))
            };

            match send_result {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        node_id = %node_id,
                        session_id = %session_id,
                        capacity = SSH_TUNNEL_BUFFER_CAPACITY,
                        "Dropping SSH tunnel due to full receive buffer"
                    );
                    let close_msg =
                        crate::crypto::secret_json::to_secret_string(&WsSshTunnelClose {
                            msg_type: "ssh_tunnel_close",
                            session_id: session_id.to_string(),
                        });
                    if let Ok(close_msg) = close_msg {
                        // TODO: This close signal is best-effort because the node write queue is
                        // also bounded. If try_send fails here, the node-side tunnel relies on
                        // its I/O timeout to clean up.
                        let _ = conn.tx.try_send(NodeOutboundMessage::Text(close_msg));
                    }
                    conn.ssh_tunnels.remove(session_id);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    conn.ssh_tunnels.remove(session_id);
                }
            }
        }
    }

    pub fn deliver_ssh_tunnel_closed(
        &self,
        node_id: &str,
        session_id: &str,
        error: Option<String>,
    ) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.ssh_tunnels.remove(session_id)
        {
            match pending {
                PendingSshTunnel::Awaiting(sender) => {
                    let _ = sender.send(Err(AppError::NodeOffline(
                        error.unwrap_or_else(|| "SSH tunnel closed before opening".to_string()),
                    )));
                }
                PendingSshTunnel::Active(tx) => {
                    let _ = tx.try_send(SshTunnelChunk::Closed(error));
                }
            }
        }
    }

    // ---- SSH exec (non-interactive command execution) ----

    pub(crate) async fn exec_ssh_command_prepared(
        &self,
        node_id: &str,
        request: NodeSshExecRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<NodeSshExecResult, NodeProxyFailure> {
        let conn = self
            .connection_for(node_id, expected_connection_id)
            .map_err(NodeProxyFailure::before_dispatch)?;
        let request_id = request.request_id.clone();

        let (resp_tx, resp_rx) = oneshot::channel();
        conn.ssh_exec_requests.insert(request_id.clone(), resp_tx);
        conn.ssh_node_exec_streams
            .insert(request_id.clone(), PendingSshNodeExecStream::default());

        let (timestamp, nonce, hmac) = prepared_signature
            .map(|prepared| {
                (
                    Some(prepared.timestamp),
                    Some(prepared.nonce),
                    Some(prepared.signature),
                )
            })
            .unwrap_or((None, None, None));

        let msg = crate::crypto::secret_json::to_secret_string(&WsSshExec {
            msg_type: "ssh_exec",
            request_id: request.request_id,
            host: request.host,
            port: request.port,
            principal: request.principal,
            auth_mode: "cert",
            private_key_pem: request.private_key_pem,
            certificate_openssh: request.certificate_openssh,
            command: request.command,
            timeout_secs: request.timeout_secs,
            timestamp,
            nonce,
            hmac,
        })
        .map_err(|e| {
            conn.ssh_exec_requests.remove(&request_id);
            NodeProxyFailure::before_dispatch(AppError::Internal(format!(
                "Failed to serialize SSH exec request: {e}"
            )))
        })?;

        match conn.tx.try_send(NodeOutboundMessage::Text(msg)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                conn.ssh_exec_requests.remove(&request_id);
                conn.ssh_node_exec_streams.remove(&request_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} write buffer full"),
                )));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                conn.ssh_exec_requests.remove(&request_id);
                conn.ssh_node_exec_streams.remove(&request_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} connection closed"),
                )));
            }
        }

        let mut pending_guard = PendingSshExecGuard::new(&conn, request_id.clone());
        drop(conn);

        // Use the configured proxy timeout plus the command timeout as the
        // total wait time (the node agent has its own timeout for the SSH
        // process, but we need a server-side deadline too).
        let total_timeout =
            std::time::Duration::from_secs(self.proxy_timeout_secs + request.timeout_secs as u64);
        let response = tokio::time::timeout(total_timeout, resp_rx).await;
        if response.is_ok() {
            pending_guard.disarm();
        }
        match response {
            Ok(Ok(result)) => {
                if let Some(ref error) = result.error {
                    Err(NodeProxyFailure::after_dispatch(map_ssh_exec_result_error(
                        error.clone(),
                        result.error_code,
                        false,
                    )))
                } else {
                    Ok(result)
                }
            }
            Ok(Err(_)) => Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                format!("Node {node_id} disconnected during SSH exec"),
            ))),
            Err(_) => Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout)),
        }
    }

    pub(crate) async fn exec_ssh_node_key_command_prepared(
        &self,
        node_id: &str,
        request: NodeSshNodeKeyExecRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<NodeSshExecResult, NodeProxyFailure> {
        let conn = self
            .connection_for(node_id, expected_connection_id)
            .map_err(NodeProxyFailure::before_dispatch)?;
        let bound = conn.destination_binding_v1;
        let prepared_signature = select_destination_signature(prepared_signature, bound)?;
        let request_id = request.request_id.clone();

        let (resp_tx, resp_rx) = oneshot::channel();
        conn.ssh_exec_requests.insert(request_id.clone(), resp_tx);
        // Mirror the cert-mode handler: pre-create the stream buffer so
        // ssh_node_exec_data frames have somewhere to land. Without this,
        // every chunk arrives at deliver_ssh_node_exec_data, finds no
        // entry, logs "Received SSH node-key data for unknown request",
        // and is dropped. Then ssh_node_exec_close resolves the oneshot
        // with an empty stream, and the follow-up ssh_exec_result frame
        // (which contains the real bytes) finds the oneshot already
        // consumed and is silently discarded.
        conn.ssh_node_exec_streams
            .insert(request_id.clone(), PendingSshNodeExecStream::default());

        let (timestamp, nonce, hmac) = prepared_signature
            .map(|prepared| {
                (
                    Some(prepared.timestamp),
                    Some(prepared.nonce),
                    Some(prepared.signature),
                )
            })
            .unwrap_or((None, None, None));

        let msg = crate::crypto::secret_json::to_secret_string(&WsSshNodeExecOpen {
            signature_version: bound.then_some(2),
            msg_type: "ssh_node_exec_open",
            request_id: request.request_id,
            service_slug: request.service_slug,
            principal: request.principal,
            auth_mode: "node_key",
            command: request.command,
            timeout_secs: request.timeout_secs,
            target_host: request.target_host,
            target_port: request.target_port,
            host_key_sha256: request.host_key_sha256,
            timestamp,
            nonce,
            hmac,
        })
        .map_err(|e| {
            conn.ssh_exec_requests.remove(&request_id);
            conn.ssh_node_exec_streams.remove(&request_id);
            NodeProxyFailure::before_dispatch(AppError::Internal(format!(
                "Failed to serialize SSH node-key exec request: {e}"
            )))
        })?;

        match conn.tx.try_send(NodeOutboundMessage::Text(msg)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                conn.ssh_exec_requests.remove(&request_id);
                conn.ssh_node_exec_streams.remove(&request_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} write buffer full"),
                )));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                conn.ssh_exec_requests.remove(&request_id);
                conn.ssh_node_exec_streams.remove(&request_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} connection closed"),
                )));
            }
        }

        let mut pending_guard = PendingSshExecGuard::new(&conn, request_id.clone());
        drop(conn);

        let total_timeout =
            std::time::Duration::from_secs(self.proxy_timeout_secs + request.timeout_secs as u64);
        let response = tokio::time::timeout(total_timeout, resp_rx).await;
        if response.is_ok() {
            pending_guard.disarm();
        }
        match response {
            Ok(Ok(result)) => {
                if let Some(ref error) = result.error {
                    Err(NodeProxyFailure::after_dispatch(map_ssh_exec_result_error(
                        error.clone(),
                        result.error_code,
                        true,
                    )))
                } else {
                    Ok(result)
                }
            }
            Ok(Err(_)) => Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                format!("Node {node_id} disconnected during SSH node-key exec"),
            ))),
            Err(_) => Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout)),
        }
    }

    /// Append a node-key SSH exec data chunk. Called by the WS reader task.
    pub fn deliver_ssh_node_exec_data(
        &self,
        node_id: &str,
        request_id: &str,
        stream: Option<&str>,
        data: Vec<u8>,
    ) {
        let Some(conn) = self.connections.get(node_id) else {
            return;
        };
        let Some(mut pending) = conn.ssh_node_exec_streams.get_mut(request_id) else {
            tracing::debug!(
                node_id = %node_id,
                request_id = %request_id,
                "Received SSH node-key data for unknown request"
            );
            return;
        };
        let chunk = String::from_utf8_lossy(&data);
        match stream.unwrap_or("stdout") {
            "stderr" => append_lossy_capped(&mut pending.stderr, &chunk),
            _ => append_lossy_capped(&mut pending.stdout, &chunk),
        }
    }

    /// Complete a node-key SSH exec from streamed chunks. Called by the WS reader task.
    pub fn deliver_ssh_node_exec_close(
        &self,
        node_id: &str,
        request_id: String,
        exit_code: i32,
        duration_ms: u64,
        timed_out: bool,
    ) {
        if let Some(conn) = self.connections.get(node_id) {
            let stream = conn
                .ssh_node_exec_streams
                .remove(&request_id)
                .map(|(_, stream)| stream)
                .unwrap_or_default();
            if let Some((_, sender)) = conn.ssh_exec_requests.remove(&request_id) {
                let _ = sender.send(NodeSshExecResult {
                    request_id,
                    exit_code,
                    stdout: stream.stdout,
                    stderr: stream.stderr,
                    duration_ms,
                    timed_out,
                    error: None,
                    error_code: None,
                });
            }
        }
    }

    /// Fail a node-key SSH exec from an explicit error frame. Called by the WS reader task.
    pub fn deliver_ssh_node_exec_error(
        &self,
        node_id: &str,
        request_id: String,
        error: String,
        error_code: Option<u32>,
        duration_ms: u64,
    ) {
        if let Some(conn) = self.connections.get(node_id) {
            conn.ssh_node_exec_streams.remove(&request_id);
            if let Some((_, sender)) = conn.ssh_exec_requests.remove(&request_id) {
                let _ = sender.send(NodeSshExecResult {
                    request_id,
                    exit_code: -1,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms,
                    timed_out: false,
                    error: Some(error),
                    error_code,
                });
            }
        }
    }

    pub async fn machine_request(
        &self,
        request: nyxid_machine::Request,
        expected_connection_id: Option<&str>,
    ) -> AppResult<nyxid_machine::Response> {
        let conn = self.connection_for(&request.node_id, expected_connection_id)?;
        if !conn
            .machine_profile
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|p| {
                request.operation.allowed(p) && (request.version == 1 || p.authority_v2())
            })
        {
            return Err(AppError::Forbidden(
                "Machine capability not advertised".into(),
            ));
        }
        let (tx, rx) = oneshot::channel();
        let id = request.request_id.clone();
        let timeout = request.parameters["timeout_secs"]
            .as_u64()
            .unwrap_or(120)
            .min(86400)
            + 15;
        let mut message = serde_json::to_value(&request)
            .map_err(|_| AppError::Internal("Machine request encoding failed".into()))?;
        message["type"] = serde_json::json!(if request.version == 2 {
            "machine_request_v2"
        } else {
            "machine_request"
        });
        let pending = conn.machine_requests.clone();
        pending.insert(id.clone(), tx);
        struct Guard {
            pending: Arc<DashMap<String, oneshot::Sender<nyxid_machine::Response>>>,
            id: String,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                self.pending.remove(&self.id);
            }
        }
        let _guard = Guard { pending, id };
        conn.tx
            .try_send(NodeOutboundMessage::Text((message.to_string()).into()))
            .map_err(|_| AppError::NodeOffline("Machine write buffer unavailable".into()))?;
        drop(conn);
        tokio::time::timeout(std::time::Duration::from_secs(timeout), rx)
            .await
            .map_err(|_| AppError::NodeProxyTimeout)?
            .map_err(|_| AppError::NodeOffline("Machine disconnected".into()))
    }

    pub fn desktop_stream(
        &self,
        node: &str,
        session: &str,
        fence: Option<&str>,
    ) -> AppResult<mpsc::Receiver<Arc<Vec<u8>>>> {
        let conn = self.connection_for(node, fence)?;
        if !conn
            .machine_profile
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|profile| nyxid_machine::Operation::DesktopOpen.allowed(profile))
        {
            return Err(AppError::MachineCapabilityDisabled);
        }
        let mut incoming = conn
            .desktop_streams
            .entry(session.to_owned())
            .or_insert_with(|| tokio::sync::broadcast::channel(2).0)
            .subscribe();
        let (tx, rx) = mpsc::channel(2);
        crate::services::shutdown::process().spawn(async move {
            loop {
                tokio::select! {
                    _=tx.closed()=>break,
                    event=incoming.recv()=>match event {
                        Ok(bytes)=> { let _=tx.try_send(bytes); },
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{},
                        Err(_)=>break,
                    }
                }
            }
        });
        Ok(rx)
    }

    pub fn deliver_desktop_frame(
        &self,
        node: &str,
        frame: &nyxid_machine::binary::Frame<'_>,
        bytes: &[u8],
    ) {
        let Some(conn) = self.connections.get(node) else {
            return;
        };
        let key = frame.id.to_string();
        if let Some(sender) = conn.desktop_streams.get(&key) {
            let _ = sender.send(Arc::new(bytes.to_vec()));
        }
        conn.desktop_streams
            .remove_if(&key, |_, sender| sender.receiver_count() == 0);
    }

    pub fn send_machine_frame(
        &self,
        node: &str,
        bytes: Vec<u8>,
        fence: Option<&str>,
    ) -> AppResult<()> {
        self.connection_for(node, fence)?
            .tx
            .try_send(NodeOutboundMessage::Binary(bytes))
            .map_err(|_| AppError::NodeOffline("Machine writer unavailable".into()))
    }

    pub fn deliver_machine_result(&self, node_id: &str, result: nyxid_machine::Response) {
        if result.result.to_string().len() > 12 * 1024 * 1024 {
            return;
        }
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, sender)) = conn.machine_requests.remove(&result.request_id)
        {
            let _ = sender.send(result);
        }
    }

    /// Deliver an ssh_exec_result from a node. Called by the WS reader task.
    pub fn deliver_ssh_exec_result(&self, node_id: &str, result: NodeSshExecResult) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, sender)) = conn.ssh_exec_requests.remove(&result.request_id)
        {
            conn.ssh_node_exec_streams.remove(&result.request_id);
            let _ = sender.send(result);
        }
    }

    // ---- Web terminal session management ----

    /// Open a web terminal session on a connected node and await the started acknowledgement.
    #[cfg(test)]
    pub(crate) async fn open_web_terminal(
        &self,
        node_id: &str,
        request: NodeWebTerminalRequest,
        signing_secret: Option<&[u8]>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> AppResult<mpsc::Receiver<WebTerminalChunk>> {
        let signature = signing_secret.map(|secret| sign_web_terminal_request(secret, &request));
        self.open_web_terminal_prepared(node_id, request, signature, None, _billing_egress_permit)
            .await
            .map_err(|failure| failure.error)
    }

    pub(crate) async fn open_web_terminal_prepared(
        &self,
        node_id: &str,
        request: NodeWebTerminalRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<mpsc::Receiver<WebTerminalChunk>, NodeProxyFailure> {
        let conn = self
            .connection_for(node_id, expected_connection_id)
            .map_err(NodeProxyFailure::before_dispatch)?;
        let session_id = request.session_id.clone();
        let (ready_tx, ready_rx) = oneshot::channel();
        conn.web_terminals
            .insert(session_id.clone(), PendingWebTerminal::Awaiting(ready_tx));

        let (auth_mode, private_key_pem, certificate_openssh) = match request.auth_mode {
            NodeWebTerminalAuthMode::Cert {
                private_key_pem,
                certificate_openssh,
            } => ("cert", Some(private_key_pem), Some(certificate_openssh)),
            NodeWebTerminalAuthMode::NodeKey => ("node_key", None, None),
        };

        let (timestamp, nonce, signature) = prepared_signature
            .map(|prepared| {
                (
                    Some(prepared.timestamp),
                    Some(prepared.nonce),
                    Some(prepared.signature),
                )
            })
            .unwrap_or((None, None, None));

        let msg = crate::crypto::secret_json::to_secret_string(&WsWebTerminalOpen {
            msg_type: "web_terminal_open",
            session_id: request.session_id,
            service_id: request.service_id,
            service_slug: request.service_slug,
            auth_mode,
            host: request.host,
            port: request.port,
            principal: request.principal,
            private_key_pem,
            certificate_openssh,
            cols: request.cols,
            rows: request.rows,
            term: "xterm-256color".to_string(),
            timestamp,
            nonce,
            hmac: signature,
        })
        .map_err(|e| {
            conn.web_terminals.remove(&session_id);
            AppError::Internal(format!(
                "Failed to serialize web terminal open request: {e}"
            ))
        })
        .map_err(NodeProxyFailure::before_dispatch)?;

        match conn.tx.try_send(NodeOutboundMessage::Text(msg)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                conn.web_terminals.remove(&session_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} write buffer full"),
                )));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                conn.web_terminals.remove(&session_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} connection closed"),
                )));
            }
        }

        drop(conn);

        let timeout = std::time::Duration::from_secs(self.proxy_timeout_secs);
        match tokio::time::timeout(timeout, ready_rx).await {
            Ok(Ok(result)) => result.map_err(NodeProxyFailure::after_dispatch),
            Ok(Err(_)) => Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                format!("Node {node_id} disconnected during web terminal open"),
            ))),
            Err(_) => {
                if let Some(conn) = self.connections.get(node_id) {
                    conn.web_terminals.remove(&session_id);
                }
                Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout))
            }
        }
    }

    /// Forward terminal input bytes to an active web terminal session on a node.
    pub fn send_web_terminal_data(
        &self,
        node_id: &str,
        session_id: &str,
        data: &[u8],
    ) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.web_terminals.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "Web terminal session {session_id} is not active"
            )));
        }

        let msg = crate::crypto::secret_json::to_secret_string(&WsWebTerminalData {
            msg_type: "web_terminal_data",
            session_id: session_id.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(data),
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize web terminal data: {e}")))?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        Ok(())
    }

    /// Send a resize event to an active web terminal session on a node.
    pub fn send_web_terminal_resize(
        &self,
        node_id: &str,
        session_id: &str,
        cols: u32,
        rows: u32,
    ) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;

        if !conn.web_terminals.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "Web terminal session {session_id} is not active"
            )));
        }
        let msg = crate::crypto::secret_json::to_secret_string(&WsWebTerminalResize {
            msg_type: "web_terminal_resize",
            session_id: session_id.to_string(),
            cols,
            rows,
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize web terminal resize: {e}")))?;

        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;

        Ok(())
    }

    /// Request closure of an active web terminal session on a node.
    pub fn close_web_terminal(&self, node_id: &str, session_id: &str) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.web_terminals.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "Web terminal session {session_id} is not active"
            )));
        }
        let msg = crate::crypto::secret_json::to_secret_string(&WsWebTerminalClose {
            msg_type: "web_terminal_close",
            session_id: session_id.to_string(),
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize web terminal close: {e}")))?;
        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;
        conn.web_terminals.remove(session_id);
        Ok(())
    }

    /// Deliver a web_terminal_started event from a node.
    pub fn deliver_web_terminal_started(&self, node_id: &str, session_id: &str) -> bool {
        let Some(conn) = self.connections.get(node_id) else {
            return false;
        };
        let dashmap::mapref::entry::Entry::Occupied(mut session) =
            conn.web_terminals.entry(session_id.to_owned())
        else {
            return false;
        };
        if matches!(session.get(), PendingWebTerminal::Active(_)) {
            return true;
        }
        let (tx, rx) = mpsc::channel(WEB_TERMINAL_BUFFER_CAPACITY);
        let PendingWebTerminal::Awaiting(sender) = session.insert(PendingWebTerminal::Active(tx))
        else {
            unreachable!("session state held under the entry lock");
        };
        if sender.send(Ok(rx)).is_err() {
            session.remove();
            return false;
        }
        true
    }

    /// Deliver web terminal output data from a node.
    pub fn deliver_web_terminal_data(&self, node_id: &str, session_id: &str, data: Vec<u8>) {
        if let Some(conn) = self.connections.get(node_id) {
            let send_result = {
                let Some(pending) = conn.web_terminals.get(session_id) else {
                    return;
                };
                let PendingWebTerminal::Active(tx) = pending.value() else {
                    return;
                };
                tx.try_send(WebTerminalChunk::Data(data))
            };

            match send_result {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        node_id = %node_id,
                        session_id = %session_id,
                        capacity = WEB_TERMINAL_BUFFER_CAPACITY,
                        "Dropping web terminal due to full receive buffer"
                    );
                    let close_msg =
                        crate::crypto::secret_json::to_secret_string(&WsWebTerminalClose {
                            msg_type: "web_terminal_close",
                            session_id: session_id.to_string(),
                        });
                    if let Ok(close_msg) = close_msg {
                        let _ = conn.tx.try_send(NodeOutboundMessage::Text(close_msg));
                    }
                    conn.web_terminals.remove(session_id);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    conn.web_terminals.remove(session_id);
                }
            }
        }
    }

    /// Deliver a web_terminal_closed event from a node.
    pub fn deliver_web_terminal_closed(
        &self,
        node_id: &str,
        session_id: &str,
        error: Option<String>,
        error_code: Option<u32>,
    ) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.web_terminals.remove(session_id)
        {
            match pending {
                PendingWebTerminal::Awaiting(sender) => {
                    let message =
                        error.unwrap_or_else(|| "Web terminal closed before starting".to_string());
                    let app_error = if error_code.is_some() {
                        map_ssh_exec_result_error(message, error_code, true)
                    } else {
                        AppError::NodeOffline(message)
                    };
                    let _ = sender.send(Err(app_error));
                }
                PendingWebTerminal::Active(tx) => {
                    let _ = tx.try_send(WebTerminalChunk::Closed(error));
                }
            }
        }
    }

    // ---- WebSocket proxy passthrough ----

    pub(crate) async fn open_ws_proxy_prepared(
        &self,
        node_id: &str,
        request: NodeWsProxyRequest,
        prepared_signature: Option<NodeRequestSignature>,
        expected_connection_id: Option<&str>,
        _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    ) -> Result<NodeWsProxySession, NodeProxyFailure> {
        let conn = self
            .connection_for(node_id, expected_connection_id)
            .map_err(NodeProxyFailure::before_dispatch)?;
        let session_id = request.session_id.clone();
        let (ready_tx, ready_rx) = oneshot::channel();
        conn.ws_proxies
            .insert(session_id.clone(), PendingWsProxy::Awaiting(ready_tx));

        let (timestamp, nonce, signature) = prepared_signature
            .map(|prepared| {
                (
                    Some(prepared.timestamp),
                    Some(prepared.nonce),
                    Some(prepared.signature),
                )
            })
            .unwrap_or((None, None, None));

        let headers_json: serde_json::Value = request
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect::<serde_json::Map<_, _>>()
            .into();

        let msg = crate::crypto::secret_json::to_secret_string(&WsProxyOpen {
            msg_type: "ws_proxy_open",
            session_id: request.session_id,
            service_slug: request.service_slug,
            base_url: request.base_url,
            path: request.path,
            query: request.query,
            headers: SecretJson(headers_json),
            ws_frame_injections: request.ws_frame_injections,
            timestamp,
            nonce,
            signature,
        })
        .map_err(|e| {
            conn.ws_proxies.remove(&session_id);
            AppError::Internal(format!("Failed to serialize ws_proxy_open: {e}"))
        })
        .map_err(NodeProxyFailure::before_dispatch)?;

        match conn.tx.try_send(NodeOutboundMessage::Text(msg)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                conn.ws_proxies.remove(&session_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} write buffer full"),
                )));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                conn.ws_proxies.remove(&session_id);
                return Err(NodeProxyFailure::before_dispatch(AppError::NodeOffline(
                    format!("Node {node_id} connection closed"),
                )));
            }
        }

        drop(conn);

        let timeout = std::time::Duration::from_secs(self.proxy_timeout_secs);
        match tokio::time::timeout(timeout, ready_rx).await {
            Ok(Ok(result)) => result.map_err(NodeProxyFailure::after_dispatch),
            Ok(Err(_)) => Err(NodeProxyFailure::after_dispatch(AppError::NodeOffline(
                format!("Node {node_id} disconnected during WS proxy open"),
            ))),
            Err(_) => {
                if let Some(conn) = self.connections.get(node_id) {
                    conn.ws_proxies.remove(&session_id);
                }
                Err(NodeProxyFailure::after_dispatch(AppError::NodeProxyTimeout))
            }
        }
    }

    /// Forward a text WS frame to a node-backed WS proxy session.
    pub fn send_ws_proxy_text(&self, node_id: &str, session_id: &str, data: &str) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.ws_proxies.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "WS proxy session {session_id} is not active"
            )));
        }
        let msg = crate::crypto::secret_json::to_secret_string(&WsProxyTextMsg {
            msg_type: "ws_proxy_text",
            session_id: session_id.to_string(),
            data: data.to_string(),
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize ws_proxy_text: {e}")))?;
        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;
        Ok(())
    }

    /// Forward a binary WS frame to a node-backed WS proxy session.
    pub fn send_ws_proxy_binary(
        &self,
        node_id: &str,
        session_id: &str,
        data: &[u8],
    ) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.ws_proxies.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "WS proxy session {session_id} is not active"
            )));
        }
        let msg = crate::crypto::secret_json::to_secret_string(&WsProxyBinaryMsg {
            msg_type: "ws_proxy_binary",
            session_id: session_id.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(data),
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize ws_proxy_binary: {e}")))?;
        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;
        Ok(())
    }

    /// Request closure of a node-backed WS proxy session.
    pub fn send_ws_proxy_close(
        &self,
        node_id: &str,
        session_id: &str,
        code: Option<u16>,
        reason: Option<String>,
    ) -> AppResult<()> {
        let conn = self
            .connections
            .get(node_id)
            .ok_or_else(|| AppError::NodeOffline(format!("Node {node_id} is not connected")))?;
        if !conn.ws_proxies.contains_key(session_id) {
            return Err(AppError::NodeOffline(format!(
                "WS proxy session {session_id} is not active"
            )));
        }
        let msg = crate::crypto::secret_json::to_secret_string(&WsProxyCloseMsg {
            msg_type: "ws_proxy_close",
            session_id: session_id.to_string(),
            code,
            reason,
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize ws_proxy_close: {e}")))?;
        conn.tx
            .try_send(NodeOutboundMessage::Text(msg))
            .map_err(|_| {
                AppError::NodeOffline(format!("Node {node_id} connection closed or buffer full"))
            })?;
        conn.ws_proxies.remove(session_id);
        Ok(())
    }

    /// Deliver a ws_proxy_opened acknowledgement from a node.
    pub fn deliver_ws_proxy_opened(
        &self,
        node_id: &str,
        session_id: &str,
        selected_protocol: Option<String>,
    ) -> bool {
        let Some(conn) = self.connections.get(node_id) else {
            return false;
        };
        let dashmap::mapref::entry::Entry::Occupied(mut session) =
            conn.ws_proxies.entry(session_id.to_owned())
        else {
            return false;
        };
        if matches!(session.get(), PendingWsProxy::Active(_)) {
            return true;
        }
        let (tx, rx) = mpsc::channel(WS_PROXY_BUFFER_CAPACITY);
        let PendingWsProxy::Awaiting(sender) = session.insert(PendingWsProxy::Active(tx)) else {
            unreachable!("session state held under the entry lock");
        };
        if sender
            .send(Ok(NodeWsProxySession {
                frames: rx,
                selected_protocol,
            }))
            .is_err()
        {
            session.remove();
            return false;
        }
        true
    }

    /// Deliver a text WS frame from the downstream through the node.
    pub fn deliver_ws_proxy_text(&self, node_id: &str, session_id: &str, data: String) {
        if let Some(conn) = self.connections.get(node_id) {
            let send_result = {
                let Some(pending) = conn.ws_proxies.get(session_id) else {
                    tracing::trace!(
                        node_id = %node_id,
                        session_id = %session_id,
                        "WS proxy text frame for unknown session"
                    );
                    return;
                };
                let PendingWsProxy::Active(tx) = pending.value() else {
                    return;
                };
                tx.try_send(WsProxyFrame::Text(data))
            };
            match send_result {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        node_id = %node_id,
                        session_id = %session_id,
                        "Dropping WS proxy due to full receive buffer"
                    );
                    conn.ws_proxies.remove(session_id);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    conn.ws_proxies.remove(session_id);
                }
            }
        }
    }

    /// Deliver a binary WS frame from the downstream through the node.
    pub fn deliver_ws_proxy_binary(&self, node_id: &str, session_id: &str, data: Vec<u8>) {
        if let Some(conn) = self.connections.get(node_id) {
            let send_result = {
                let Some(pending) = conn.ws_proxies.get(session_id) else {
                    tracing::trace!(
                        node_id = %node_id,
                        session_id = %session_id,
                        "WS proxy binary frame for unknown session"
                    );
                    return;
                };
                let PendingWsProxy::Active(tx) = pending.value() else {
                    return;
                };
                tx.try_send(WsProxyFrame::Binary(data))
            };
            match send_result {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        node_id = %node_id,
                        session_id = %session_id,
                        "Dropping WS proxy due to full receive buffer"
                    );
                    conn.ws_proxies.remove(session_id);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    conn.ws_proxies.remove(session_id);
                }
            }
        }
    }

    /// Deliver a metadata-only WS frame injection signal from the node.
    pub fn deliver_ws_frame_injected(
        &self,
        node_id: &str,
        session_id: &str,
        trigger_kind: String,
        frame_index: usize,
    ) {
        if let Some(conn) = self.connections.get(node_id) {
            let send_result = {
                let Some(pending) = conn.ws_proxies.get(session_id) else {
                    tracing::trace!(
                        node_id = %node_id,
                        session_id = %session_id,
                        "WS frame injection signal for unknown session"
                    );
                    return;
                };
                let PendingWsProxy::Active(tx) = pending.value() else {
                    return;
                };
                tx.try_send(WsProxyFrame::Injected {
                    trigger_kind,
                    frame_index,
                })
            };
            match send_result {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        node_id = %node_id,
                        session_id = %session_id,
                        "Dropping WS proxy due to full receive buffer"
                    );
                    conn.ws_proxies.remove(session_id);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    conn.ws_proxies.remove(session_id);
                }
            }
        }
    }

    /// Deliver a ws_proxy_closed from the node (downstream closed).
    pub fn deliver_ws_proxy_closed(
        &self,
        node_id: &str,
        session_id: &str,
        code: Option<u16>,
        reason: Option<String>,
    ) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.ws_proxies.remove(session_id)
        {
            match pending {
                PendingWsProxy::Awaiting(sender) => {
                    let _ = sender.send(Err(AppError::NodeOffline(
                        reason.unwrap_or_else(|| "WS proxy closed before opening".to_string()),
                    )));
                }
                PendingWsProxy::Active(tx) => {
                    let _ = tx.try_send(WsProxyFrame::Closed { code, reason });
                }
            }
        }
    }

    /// Deliver a ws_proxy_error from the node.
    pub fn deliver_ws_proxy_error(&self, node_id: &str, session_id: &str, error: &str) {
        if let Some(conn) = self.connections.get(node_id)
            && let Some((_, pending)) = conn.ws_proxies.remove(session_id)
        {
            match pending {
                PendingWsProxy::Awaiting(sender) => {
                    let refusal = if error == "node_credential_destination_mismatch" {
                        AppError::NodeCredentialDestinationMismatch
                    } else {
                        AppError::WsProxyDownstream(error.to_string())
                    };
                    let _ = sender.send(Err(refusal));
                }
                PendingWsProxy::Active(tx) => {
                    let _ = tx.try_send(WsProxyFrame::Error(error.to_string()));
                }
            }
        }
    }
}

/// Compute HMAC-SHA256 signature for a WS proxy open request.
#[allow(clippy::too_many_arguments)]
pub fn compute_ws_proxy_hmac_signature(
    secret: &[u8],
    timestamp: &str,
    nonce: &str,
    session_id: &str,
    service_slug: &str,
    base_url: &str,
    path: &str,
    query: Option<&str>,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let message = SecretText::from(
        [
            timestamp,
            nonce,
            session_id,
            service_slug,
            base_url,
            path,
            query.unwrap_or(""),
        ]
        .join("\n"),
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_ws_proxy_request(secret: &[u8], request: &NodeWsProxyRequest) -> NodeRequestSignature {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let nonce = uuid::Uuid::new_v4().to_string();
    let signature = compute_ws_proxy_hmac_signature(
        secret,
        &timestamp,
        &nonce,
        &request.session_id,
        &request.service_slug,
        &request.base_url,
        &request.path,
        request.query.as_deref(),
    );
    NodeRequestSignature {
        destination_signature: None,
        timestamp,
        nonce,
        signature,
    }
}

struct ProxyUploadTask {
    manager: Arc<NodeWsManager>,
    node_id: String,
    request_id: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for ProxyUploadTask {
    fn drop(&mut self) {
        self.task.abort();
        self.manager
            .cancel_proxy_request(&self.node_id, &self.request_id);
        if let Ok(id) = uuid::Uuid::parse_str(&self.request_id)
            && let Ok(frame) = (nyxid_machine::binary::Frame {
                kind: nyxid_machine::binary::Kind::ProxyUploadAbort,
                id,
                sequence: 0,
                end: true,
                bytes: &[],
            })
            .encode()
            && let Some(conn) = self.manager.connections.get(&self.node_id)
        {
            let _ = conn.tx.try_send(NodeOutboundMessage::Binary(frame));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::time::Duration;

    fn billing_egress_permit(
        ingress: crate::services::billing::BillingIngress,
    ) -> crate::services::billing::route_inventory::BillingEgressPermit {
        crate::services::billing::route_inventory::enforce_billing_egress_classification(
            Some(crate::services::billing::route_inventory::BillingRoutePolicy::Metered(ingress)),
            ingress,
        )
        .expect("test billing route classification must be valid")
    }

    tokio::task_local! {
        static BEFORE_PROXY_WIRE: std::cell::RefCell<Option<futures::future::BoxFuture<'static, AppResult<()>>>>;
    }
    pub(super) async fn before_proxy_wire() -> AppResult<()> {
        if let Some(hook) = BEFORE_PROXY_WIRE
            .try_with(|slot| slot.borrow_mut().take())
            .ok()
            .flatten()
        {
            hook.await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn pre_wire_refusal_drop_and_cancellation_do_not_cancel_or_close_shared_node() {
        for outcome in ["refuse", "drop", "cancel"] {
            let manager = NodeWsManager::new(5, 100);
            let (tx, mut rx) = mpsc::channel(1);
            manager.register_connection_with_id("node", "socket".into(), tx);
            manager.record_capabilities(
                "node",
                &NodeCapabilitiesMsg {
                    http_cancellation: true,
                    ..Default::default()
                },
            );
            let close = manager
                .connections
                .get("node")
                .unwrap()
                .close_tx
                .subscribe();
            manager
                .connections
                .get("node")
                .unwrap()
                .tx
                .try_send(NodeOutboundMessage::Text("occupied".to_owned().into()))
                .unwrap();
            let reached = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            let (arrived, proceed) = (reached.clone(), release.clone());
            let hook: futures::future::BoxFuture<'static, AppResult<()>> = Box::pin(async move {
                arrived.notify_one();
                if outcome == "refuse" {
                    return Err(AppError::Forbidden("synthetic pre-wire refusal".into()));
                }
                proceed.notified().await;
                Ok(())
            });
            let mut pending = Box::pin(BEFORE_PROXY_WIRE.scope(
                std::cell::RefCell::new(Some(hook)),
                manager.send_proxy_request_classified_prepared(
                    "node",
                    cancellation_request("never-sent"),
                    None,
                    Some("socket"),
                    billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
                ),
            ));
            if outcome == "refuse" {
                let failure = pending.await.err().expect("pre-wire refusal");
                assert!(!failure.dispatched);
            } else {
                tokio::time::timeout(Duration::from_secs(1),async {
                    tokio::select! { _ = reached.notified()=>{}, _ = &mut pending=>panic!("guard must wait") }
                }).await.unwrap();
                assert!(!manager.has_pending_proxy_request("node", "never-sent"));
                if outcome == "cancel" {
                    manager
                        .cancel_proxy_request_if("node", "socket", "never-sent")
                        .unwrap();
                    release.notify_one();
                    let failure = pending.await.err().expect("cancelled before enqueue");
                    assert!(!failure.dispatched);
                    assert!(matches!(failure.error, AppError::ClientDisconnected));
                } else {
                    drop(pending);
                }
            }
            assert!(!manager.has_pending_proxy_request("node", "never-sent"));
            assert!(
                close.borrow().is_none(),
                "a no-send refusal cannot close the shared connection"
            );
            let NodeOutboundMessage::Text(occupied) = rx.try_recv().unwrap() else {
                panic!("sentinel")
            };
            assert_eq!(occupied.as_str(), "occupied");
            assert!(
                rx.try_recv().is_err(),
                "neither request nor cancellation was queued"
            );
            assert!(manager.has_connection("node", "socket"));
            // Ordinary traffic on the same socket still completes, without a
            // cancellation frame or a connection lifecycle signal.
            let ordinary = manager.send_proxy_request_classified_prepared(
                "node",
                cancellation_request("ordinary"),
                None,
                Some("socket"),
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            );
            let respond = async {
                let NodeOutboundMessage::Text(frame) = rx.recv().await.unwrap() else {
                    panic!("ordinary request")
                };
                let frame: Value = serde_json::from_str(&frame).unwrap();
                assert_eq!(frame["type"], "proxy_request");
                assert_eq!(frame["request_id"], "ordinary");
                manager.deliver_proxy_response(
                    "node",
                    NodeProxyResponse {
                        request_id: "ordinary".into(),
                        status: 200,
                        headers: vec![],
                        body: b"synthetic".to_vec(),
                    },
                );
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
                tokio::join!(ordinary, respond)
            })
            .await
            .unwrap();
            assert!(result.is_ok());
            assert!(rx.try_recv().is_err());
            assert!(close.borrow().is_none());
        }
    }

    #[tokio::test]
    async fn pool_node_cancel_queue_failure_closes_only_capable_session() {
        for capable in [false, true] {
            let manager = NodeWsManager::new(30, 100);
            let (tx, mut rx) = mpsc::channel(1);
            manager.register_connection_with_id("node", "socket".into(), tx);
            manager.record_capabilities(
                "node",
                &NodeCapabilitiesMsg {
                    http_cancellation: capable,
                    ..Default::default()
                },
            );
            let conn = manager.connections.get("node").unwrap();
            let close = conn.close_tx.subscribe();
            conn.tx
                .try_send(NodeOutboundMessage::Text(
                    "already queued".to_owned().into(),
                ))
                .unwrap();
            send_proxy_cancel(&conn.tx, &conn.close_tx, "request", &conn.capabilities);
            assert_eq!(close.borrow().is_some(), capable);
            assert!(matches!(
                rx.recv().await,
                Some(NodeOutboundMessage::Text(_))
            ));
            assert!(
                !conn.tx.is_closed(),
                "receiver remains owned by the same session"
            );
        }
    }

    fn cancellation_request(id: &str) -> NodeProxyRequest {
        NodeProxyRequest {
            target_id: None,
            request_id: id.into(),
            service_id: "service".into(),
            service_slug: "service".into(),
            base_url: "http://127.0.0.1".into(),
            method: "GET".into(),
            path: "/".into(),
            query: None,
            headers: Vec::new().into(),
            body: None,
        }
    }

    #[tokio::test]
    async fn destination_binding_negotiates_per_socket_and_surfaces_refusal() {
        let key = uuid::Uuid::new_v4();
        for bound in [false, true] {
            let manager = NodeWsManager::new(5, 100);
            let (tx, mut rx) = mpsc::channel(4);
            manager.register_negotiated_connection("node", "socket".into(), tx, bound);
            let request = cancellation_request("binding");
            let send = manager.send_proxy_request_classified(
                "node",
                request.clone(),
                Some(key.as_bytes()),
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            );
            let receive = async {
                let Some(NodeOutboundMessage::Text(frame)) = rx.recv().await else {
                    panic!("expected proxy request")
                };
                let frame: Value = serde_json::from_str(&frame).unwrap();
                let signature = frame["signature"].as_str().unwrap();
                let verify = |message: &Value| {
                    nyxid_node_proxy_test::verify_request_signature(
                        message,
                        &hex::encode(key.as_bytes()),
                        signature,
                    )
                };
                assert!(verify(&frame));
                if bound {
                    assert_eq!(frame["signature_version"], 3);
                    for field in ["service_id", "service_slug", "base_url", "path", "query"] {
                        let mut other = frame.clone();
                        other[field] =
                            format!("{}-changed", frame[field].as_str().unwrap_or_default()).into();
                        assert!(!verify(&other), "{field}");
                    }
                } else {
                    assert!(frame.get("signature_version").is_none());
                }
                manager.deliver_proxy_error(
                    "node",
                    "binding",
                    "refused",
                    403,
                    false,
                    Some("node_credential_destination_mismatch"),
                );
            };
            let (result, ()) = tokio::join!(send, receive);
            let error = result.err().unwrap();
            assert!(!error.dispatched);
            assert_eq!(error.error.error_code(), 8014);
        }
    }

    #[tokio::test]
    async fn pool_node_own_header_timeout_cancels_provider_and_cleans_pending() {
        let manager = NodeWsManager::new(1, 100);
        let (tx, mut rx) = mpsc::channel(256);
        manager.register_connection_with_id("pool-node", "socket".into(), tx);
        manager.record_capabilities(
            "pool-node",
            &NodeCapabilitiesMsg {
                http_cancellation: true,
                ..Default::default()
            },
        );
        let failure = manager
            .send_proxy_request_classified_prepared(
                "pool-node",
                cancellation_request("timed-request"),
                None,
                Some("socket"),
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
            .err()
            .expect("request must time out");
        assert!(matches!(failure.error, AppError::NodeProxyTimeout));
        assert!(!manager.has_pending_proxy_request("pool-node", "timed-request"));
        let _request = rx.recv().await.unwrap();
        let NodeOutboundMessage::Text(cancel) =
            tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("cancel expected")
        };
        let cancel: Value = serde_json::from_str(&cancel).unwrap();
        assert_eq!(cancel["type"], "proxy_cancel");
        assert_eq!(cancel["request_id"], "timed-request");
    }

    #[tokio::test]
    async fn pool_node_dropped_header_wait_cancels_transport_and_cleans_pending() {
        let manager = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(256);
        manager.register_connection_with_id("pool-node", "socket".into(), tx);
        manager.record_capabilities(
            "pool-node",
            &NodeCapabilitiesMsg {
                http_cancellation: true,
                ..Default::default()
            },
        );
        let mut pending = Box::pin(manager.send_proxy_request_classified_prepared(
            "pool-node",
            cancellation_request("pool-request"),
            None,
            Some("socket"),
            billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
        ));
        tokio::select! {
            message = rx.recv() => { assert!(message.is_some()); }
            _ = &mut pending => panic!("request must wait for headers"),
        }
        assert!(manager.has_pending_proxy_request("pool-node", "pool-request"));
        drop(pending);
        assert!(!manager.has_pending_proxy_request("pool-node", "pool-request"));
        let message = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let NodeOutboundMessage::Text(message) = message else {
            panic!("expected cancellation frame")
        };
        let frame: Value = serde_json::from_str(&message).unwrap();
        assert_eq!(frame["type"], "proxy_cancel");
        assert_eq!(frame["request_id"], "pool-request");
    }

    #[tokio::test]
    async fn pool_node_dropped_stream_cancels_transport_and_cleans_pending() {
        let manager = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(256);
        manager.register_connection_with_id("pool-node", "socket".into(), tx);
        manager.record_capabilities(
            "pool-node",
            &NodeCapabilitiesMsg {
                http_cancellation: true,
                ..Default::default()
            },
        );
        let mut pending = Box::pin(manager.send_proxy_request_classified_prepared(
            "pool-node",
            cancellation_request("pool-stream"),
            None,
            Some("socket"),
            billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
        ));
        tokio::select! {
            message = rx.recv() => { assert!(message.is_some()); }
            _ = &mut pending => panic!("request must wait for headers"),
        }
        assert!(manager.deliver_stream_start("pool-node", "pool-stream", 200, Vec::new()));
        let response = pending.await.unwrap_or_else(|_| panic!("stream response"));
        drop(response);
        let message = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let NodeOutboundMessage::Text(message) = message else {
            panic!("expected cancellation frame")
        };
        let frame: Value = serde_json::from_str(&message).unwrap();
        assert_eq!(frame["type"], "proxy_cancel");
        assert!(!manager.has_pending_proxy_request("pool-node", "pool-stream"));
    }

    #[tokio::test]
    async fn pool_node_overflow_and_disconnect_close_receiver_without_sender_leaks() {
        for overflow in [true, false] {
            let manager = NodeWsManager::new(30, 100);
            let (tx, mut outbound) = mpsc::channel(256);
            manager.register_connection_with_id("pool-node", "socket".into(), tx);
            manager.record_capabilities(
                "pool-node",
                &NodeCapabilitiesMsg {
                    http_cancellation: true,
                    ..Default::default()
                },
            );
            let mut pending = Box::pin(manager.send_proxy_request_classified_prepared(
                "pool-node",
                cancellation_request("pool-stream"),
                None,
                Some("socket"),
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            ));
            tokio::select! { message = outbound.recv() => { assert!(message.is_some()); } _ = &mut pending => panic!("waiting for headers"), }
            assert!(manager.deliver_stream_start("pool-node", "pool-stream", 200, Vec::new()));
            let ProxyResponseType::Streaming(mut stream) =
                pending.await.unwrap_or_else(|_| panic!("stream response"))
            else {
                panic!("expected stream");
            };
            if overflow {
                for _ in 0..=STREAM_BUFFER_CAPACITY {
                    manager.deliver_stream_chunk("pool-node", "pool-stream", vec![1]);
                }
                let NodeOutboundMessage::Text(frame) =
                    tokio::time::timeout(Duration::from_secs(1), outbound.recv())
                        .await
                        .unwrap()
                        .unwrap()
                else {
                    panic!("cancellation frame");
                };
                assert_eq!(
                    serde_json::from_str::<Value>(&frame).unwrap()["type"],
                    "proxy_cancel"
                );
            } else {
                assert!(manager.unregister_connection_if("pool-node", "socket"));
            }
            tokio::time::timeout(Duration::from_secs(1), async {
                while stream.recv().await.is_some() {}
            })
            .await
            .expect("last sender removal must close stream immediately");
            assert!(!manager.has_pending_proxy_request("pool-node", "pool-stream"));
        }
    }

    #[tokio::test]
    async fn pool_node_normal_end_does_not_send_cancellation() {
        let manager = NodeWsManager::new(30, 100);
        let (tx, mut outbound) = mpsc::channel(256);
        manager.register_connection_with_id("pool-node", "socket".into(), tx);
        manager.record_capabilities(
            "pool-node",
            &NodeCapabilitiesMsg {
                http_cancellation: true,
                ..Default::default()
            },
        );
        let mut pending = Box::pin(manager.send_proxy_request_classified_prepared(
            "pool-node",
            cancellation_request("pool-stream"),
            None,
            Some("socket"),
            billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
        ));
        tokio::select! { _ = outbound.recv() => {} _ = &mut pending => panic!("waiting for headers"), }
        assert!(manager.deliver_stream_start("pool-node", "pool-stream", 200, Vec::new()));
        let response = pending.await.unwrap_or_else(|_| panic!("stream response"));
        manager.deliver_stream_end("pool-node", "pool-stream");
        drop(response);
        assert!(outbound.try_recv().is_err());
    }

    #[test]
    fn node_proxy_ws_limit_accounts_for_base64_and_envelope_overhead() {
        let raw_limit: usize = 100 * 1024 * 1024;
        let base64_len = raw_limit.div_ceil(3) * 4;

        assert!(
            node_proxy_ws_message_size_limit(raw_limit)
                >= base64_len + NODE_PROXY_MESSAGE_OVERHEAD_BYTES
        );
    }

    #[tokio::test]
    async fn replaced_connection_rejects_dispatch_for_previous_fence() {
        let manager = NodeWsManager::new(30, 100);
        let (old_tx, _old_rx) = mpsc::channel(256);
        manager.register_connection_with_id("node-1", "connection-a".to_string(), old_tx);
        let (new_tx, mut new_rx) = mpsc::channel(256);
        manager.register_connection_with_id("node-1", "connection-b".to_string(), new_tx);

        let result = manager
            .send_proxy_request_classified_prepared(
                "node-1",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "request-1".to_string(),
                    service_id: "service-1".to_string(),
                    service_slug: "service".to_string(),
                    base_url: "https://example.test".to_string(),
                    method: "GET".to_string(),
                    path: "/resource".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: None,
                },
                None,
                Some("connection-a"),
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await;

        let failure = match result {
            Err(failure) => failure,
            Ok(_) => panic!("stale owner fence must not dispatch to replacement socket"),
        };
        assert!(!failure.dispatched);
        assert!(matches!(failure.error, AppError::NodeOffline(_)));
        assert!(new_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn proxy_cancel_arriving_before_dispatch_prevents_socket_enqueue() {
        let manager = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(256);
        manager.register_connection_with_id("node-1", "connection-a".to_string(), tx);
        manager
            .cancel_proxy_request_if("node-1", "connection-a", "request-cancelled")
            .expect("record cancellation");

        let result = manager
            .send_proxy_request_classified_prepared(
                "node-1",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "request-cancelled".to_string(),
                    service_id: "service-1".to_string(),
                    service_slug: "service".to_string(),
                    base_url: "https://example.test".to_string(),
                    method: "POST".to_string(),
                    path: "/resource".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: None,
                },
                None,
                Some("connection-a"),
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await;

        let failure = match result {
            Err(failure) => failure,
            Ok(_) => panic!("cancelled request must not reach the node"),
        };
        assert!(!failure.dispatched);
        assert!(matches!(failure.error, AppError::ClientDisconnected));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn advertised_node_proxy_body_limit_rejects_before_dispatch() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-small", tx);
        mgr.record_capabilities(
            "node-small",
            &NodeCapabilitiesMsg {
                machine: None,
                http_signature_v2: false,
                proxy_upload_v1: false,
                http_cancellation: false,
                proxy_max_body_size: Some(4),
                ..NodeCapabilitiesMsg::default()
            },
        );

        let result = mgr
            .send_proxy_request(
                "node-small",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "request-1".to_string(),
                    service_id: "service-1".to_string(),
                    service_slug: "service".to_string(),
                    base_url: "https://example.test".to_string(),
                    method: "POST".to_string(),
                    path: "/upload".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: Some(vec![0; 5]),
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("node body limit must reject before dispatch"),
        };

        assert!(matches!(
            error,
            AppError::RequestBodyTooLarge { max_bytes: 4, .. }
        ));
        assert!(rx.try_recv().is_err(), "oversize body must not be queued");
    }

    #[tokio::test]
    async fn legacy_node_proxy_body_limit_rejects_before_dispatch() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-legacy", tx);
        mgr.mark_status_update_received("node-legacy");

        let result = mgr
            .send_proxy_request(
                "node-legacy",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "request-legacy".to_string(),
                    service_id: "service-1".to_string(),
                    service_slug: "service".to_string(),
                    base_url: "https://example.test".to_string(),
                    method: "POST".to_string(),
                    path: "/upload".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: Some(vec![0; LEGACY_NODE_PROXY_MAX_BODY_SIZE + 1]),
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("legacy node body limit must reject before dispatch"),
        };

        assert!(matches!(
            error,
            AppError::RequestBodyTooLarge {
                max_bytes: LEGACY_NODE_PROXY_MAX_BODY_SIZE,
                ..
            }
        ));
        assert!(rx.try_recv().is_err(), "oversize body must not be queued");
    }

    #[test]
    fn register_and_check_connected() {
        let mgr = NodeWsManager::new(30, 100);
        assert!(!mgr.is_connected("node-1"));

        let (tx, _rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);
        assert!(mgr.is_connected("node-1"));

        mgr.unregister_connection("node-1");
        assert!(!mgr.is_connected("node-1"));
    }

    #[test]
    fn connected_node_ids_returns_all() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx1, _rx1) = mpsc::channel(256);
        let (tx2, _rx2) = mpsc::channel(256);
        mgr.register_connection("node-a", tx1);
        mgr.register_connection("node-b", tx2);

        let mut ids = mgr.connected_node_ids();
        ids.sort();
        assert_eq!(ids, vec!["node-a", "node-b"]);
    }

    #[tokio::test]
    async fn replacement_signals_close_even_with_full_queue_and_retained_senders() {
        let manager = NodeWsManager::new(30, 10);
        let (old_tx, _old_rx) = mpsc::channel(1);
        let retained_sender = old_tx.clone();
        old_tx
            .try_send(NodeOutboundMessage::Text(
                ("queued request".to_string()).into(),
            ))
            .unwrap();
        let (pending, mut close) =
            manager.register_connection_with_id("node-a", "old".to_string(), old_tx);
        let (reply, result) = oneshot::channel();
        pending.insert("in-flight".to_string(), PendingRequest::Awaiting(reply));
        let (new_tx, _new_rx) = mpsc::channel(1);
        manager.register_connection_with_id("node-a", "new".to_string(), new_tx);
        tokio::time::timeout(std::time::Duration::from_secs(1), close.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            &*close.borrow(),
            Some(NodeOutboundMessage::Close { code: 4007, .. })
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), result)
                .await
                .unwrap()
                .is_err(),
            "replacement must fail old in-flight requests immediately"
        );
        assert!(pending.is_empty());
        assert_eq!(
            retained_sender.capacity(),
            0,
            "normal queue was full throughout replacement"
        );
        assert!(!manager.unregister_connection_if("node-a", "old"));
        assert!(manager.has_connection("node-a", "new"));
    }

    #[tokio::test]
    async fn removal_between_publication_and_readiness_retains_close_signal() {
        let manager = NodeWsManager::new(30, 10);
        let (tx, _rx) = mpsc::channel(1);
        let (_, mut close_rx) =
            manager.register_connection_with_id("node", "connection".to_string(), tx);
        assert!(
            manager
                .disconnect_connection_if("node", "connection", 4006, "deleted")
                .await
        );
        // Registration returned the receiver before publication. No lookup or
        // subscription is needed after an awaited auth_ok write completes.
        tokio::time::timeout(std::time::Duration::from_secs(1), close_rx.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            &*close_rx.borrow(),
            Some(NodeOutboundMessage::Close { code: 4006, .. })
        ));
        assert!(!manager.is_connected("node"));
    }

    #[tokio::test]
    async fn setup_serializes_same_node_without_blocking_other_nodes() {
        let manager = Arc::new(NodeWsManager::new(30, 10));
        let first = manager.lock_connection_setup("node-a").await;
        let waiting = manager.lock_connection_setup("node-a");
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting)
                .await
                .is_err()
        );
        let other = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            manager.lock_connection_setup("node-b"),
        )
        .await
        .unwrap();
        drop(first);
        let next = tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
            .await
            .unwrap();
        drop((next, other));
    }

    #[test]
    fn stale_reader_cannot_unregister_replacement_connection() {
        let mgr = NodeWsManager::new(30, 100);
        let (old_tx, _old_rx) = mpsc::channel(256);
        mgr.register_connection_with_id("node-a", "old".to_string(), old_tx);
        let (new_tx, _new_rx) = mpsc::channel(256);
        mgr.register_connection_with_id("node-a", "new".to_string(), new_tx);

        assert!(!mgr.unregister_connection_if("node-a", "old"));
        assert!(mgr.has_connection("node-a", "new"));
        assert!(mgr.unregister_connection_if("node-a", "new"));
        assert!(!mgr.is_connected("node-a"));
    }

    #[test]
    fn heartbeat_ping_fails_for_disconnected_node() {
        let mgr = NodeWsManager::new(30, 100);
        assert!(mgr.send_heartbeat_ping("unknown").is_err());
    }

    #[tokio::test]
    async fn web_terminal_closed_1012_maps_to_host_key_mismatch_before_start() {
        let mgr = std::sync::Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let open_mgr = std::sync::Arc::clone(&mgr);
        let open_task = tokio::spawn(async move {
            open_mgr
                .open_web_terminal(
                    "node-1",
                    NodeWebTerminalRequest {
                        session_id: "session-1".to_string(),
                        service_id: "service-1".to_string(),
                        service_slug: "ssh-service".to_string(),
                        auth_mode: NodeWebTerminalAuthMode::Cert {
                            private_key_pem: ("redacted-private-key".to_string()).into(),
                            certificate_openssh: "redacted-cert".to_string(),
                        },
                        host: "ssh.example".to_string(),
                        port: 22,
                        principal: "ubuntu".to_string(),
                        cols: 80,
                        rows: 24,
                    },
                    None,
                    billing_egress_permit(crate::services::billing::BillingIngress::SshWebTerminal),
                )
                .await
        });

        let outbound = rx.recv().await.expect("web terminal open sent");
        assert!(matches!(outbound, NodeOutboundMessage::Text(_)));

        mgr.deliver_web_terminal_closed(
            "node-1",
            "session-1",
            Some("SSH host key mismatch: expected SHA256:a, got SHA256:b".to_string()),
            Some(1012),
        );

        let result = open_task.await.expect("open task joins");
        assert!(
            matches!(result, Err(AppError::SshHostKeyMismatch(message)) if message.contains("expected SHA256:a"))
        );
    }

    #[test]
    fn hmac_signature_is_deterministic() {
        let secret = b"test-secret-key-bytes-here-32byt";
        let sig1 = compute_hmac_signature(
            secret,
            "2026-03-12T10:00:00Z",
            "nonce-123",
            "POST",
            "/v1/chat/completions",
            Some("stream=true"),
            Some(b"hello"),
        );
        let sig2 = compute_hmac_signature(
            secret,
            "2026-03-12T10:00:00Z",
            "nonce-123",
            "POST",
            "/v1/chat/completions",
            Some("stream=true"),
            Some(b"hello"),
        );
        assert_eq!(sig1, sig2);
        assert!(!sig1.is_empty());
    }

    #[test]
    fn hmac_signature_changes_with_different_input() {
        let secret = b"test-secret-key-bytes-here-32byt";
        let sig1 = compute_hmac_signature(
            secret,
            "2026-03-12T10:00:00Z",
            "nonce-123",
            "POST",
            "/v1/chat/completions",
            None,
            None,
        );
        let sig2 = compute_hmac_signature(
            secret,
            "2026-03-12T10:00:00Z",
            "nonce-456",
            "POST",
            "/v1/chat/completions",
            None,
            None,
        );
        assert_ne!(sig1, sig2);
    }

    #[test]
    fn ssh_exec_hmac_covers_command_certificate_and_auth_mode() {
        let secret = b"test-secret-key-bytes-here-32byt";
        let base = SshExecHmacEnvelope {
            timestamp: "2026-03-12T10:00:00Z",
            nonce: "nonce-123",
            request_id: "req-1",
            host: "10.0.0.5",
            port: 22,
            principal: "ubuntu",
            auth_mode: "cert",
            command: "uptime",
            certificate_openssh: "ssh-rsa-cert-v01@openssh.com AAAATEST user-cert",
        };
        let sig1 = compute_ssh_exec_hmac_signature(secret, SshExecHmacEnvelope { ..base });
        let sig2 = compute_ssh_exec_hmac_signature(secret, SshExecHmacEnvelope { ..base });
        assert_eq!(sig1, sig2);

        let different_command = compute_ssh_exec_hmac_signature(
            secret,
            SshExecHmacEnvelope {
                command: "whoami",
                ..base
            },
        );
        let different_cert = compute_ssh_exec_hmac_signature(
            secret,
            SshExecHmacEnvelope {
                certificate_openssh: "ssh-rsa-cert-v01@openssh.com AAAAOTHER user-cert",
                ..base
            },
        );
        let different_auth_mode = compute_ssh_exec_hmac_signature(
            secret,
            SshExecHmacEnvelope {
                auth_mode: "node_key",
                ..base
            },
        );

        assert_ne!(sig1, different_command);
        assert_ne!(sig1, different_cert);
        assert_ne!(sig1, different_auth_mode);
    }

    #[test]
    fn ssh_node_exec_hmac_covers_request_id_auth_mode_and_command() {
        let secret = b"test-secret-key-bytes-here-32byt";
        let base = compute_ssh_node_exec_hmac_signature(
            secret,
            SshNodeExecHmacEnvelope {
                timestamp: "2026-03-12T10:00:00Z",
                nonce: "nonce-123",
                request_id: "req-1",
                service_slug: "routeros",
                principal: "nyxid-ro",
                auth_mode: "node_key",
                command: "/system identity print",
            },
        );
        let different_auth_mode = compute_ssh_node_exec_hmac_signature(
            secret,
            SshNodeExecHmacEnvelope {
                timestamp: "2026-03-12T10:00:00Z",
                nonce: "nonce-123",
                request_id: "req-1",
                service_slug: "routeros",
                principal: "nyxid-ro",
                auth_mode: "cert",
                command: "/system identity print",
            },
        );
        let different_request_id = compute_ssh_node_exec_hmac_signature(
            secret,
            SshNodeExecHmacEnvelope {
                timestamp: "2026-03-12T10:00:00Z",
                nonce: "nonce-123",
                request_id: "req-2",
                service_slug: "routeros",
                principal: "nyxid-ro",
                auth_mode: "node_key",
                command: "/system identity print",
            },
        );
        let different_command = compute_ssh_node_exec_hmac_signature(
            secret,
            SshNodeExecHmacEnvelope {
                timestamp: "2026-03-12T10:00:00Z",
                nonce: "nonce-123",
                request_id: "req-1",
                service_slug: "routeros",
                principal: "nyxid-ro",
                auth_mode: "node_key",
                command: "/system reboot",
            },
        );

        assert_ne!(base, different_auth_mode);
        assert_ne!(base, different_request_id);
        assert_ne!(base, different_command);
    }

    #[test]
    fn web_terminal_hmac_covers_auth_mode_service_slug_and_auth_material() {
        let secret = b"test-secret-key-bytes-here-32byt";
        let base = WebTerminalHmacEnvelope {
            timestamp: "2026-03-12T10:00:00Z",
            nonce: "nonce-123",
            session_id: "term-1",
            host: "10.0.0.5",
            port: 22,
            principal: "ubuntu",
            auth_mode: "cert",
            service_slug: "linux-host",
            auth_material: "ssh-rsa-cert-v01@openssh.com AAAATEST user-cert",
        };
        let sig1 = compute_web_terminal_hmac_signature(secret, WebTerminalHmacEnvelope { ..base });
        let sig2 = compute_web_terminal_hmac_signature(secret, WebTerminalHmacEnvelope { ..base });
        assert_eq!(sig1, sig2);

        let different_auth_mode = compute_web_terminal_hmac_signature(
            secret,
            WebTerminalHmacEnvelope {
                auth_mode: "node_key",
                auth_material: "",
                ..base
            },
        );
        let different_service_slug = compute_web_terminal_hmac_signature(
            secret,
            WebTerminalHmacEnvelope {
                service_slug: "routeros",
                ..base
            },
        );
        let different_auth_material = compute_web_terminal_hmac_signature(
            secret,
            WebTerminalHmacEnvelope {
                auth_material: "ssh-rsa-cert-v01@openssh.com AAAAOTHER user-cert",
                ..base
            },
        );

        assert_ne!(sig1, different_auth_mode);
        assert_ne!(sig1, different_service_slug);
        assert_ne!(sig1, different_auth_material);
    }

    #[test]
    fn ws_proxy_hmac_signature_changes_with_query() {
        let secret = b"test-secret-key-bytes-here-32byt";
        let sig1 = compute_ws_proxy_hmac_signature(
            secret,
            "2026-03-12T10:00:00Z",
            "nonce-123",
            "sess-1",
            "openclaw",
            "https://gateway.example.com",
            "/socket",
            Some("stream=true"),
        );
        let sig2 = compute_ws_proxy_hmac_signature(
            secret,
            "2026-03-12T10:00:00Z",
            "nonce-123",
            "sess-1",
            "openclaw",
            "https://gateway.example.com",
            "/socket",
            Some("stream=false"),
        );

        assert_ne!(sig1, sig2);
    }

    #[tokio::test]
    async fn send_proxy_request_upgrades_to_streaming() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let mgr_clone = mgr.clone();
        let responder = tokio::spawn(async move {
            let Some(NodeOutboundMessage::Text(msg)) = rx.recv().await else {
                panic!("expected outbound proxy request");
            };
            let parsed: Value = serde_json::from_str(&msg).expect("valid json");
            let request_id = parsed["request_id"].as_str().expect("request id");
            assert_eq!(parsed["base_url"].as_str(), Some("https://api.example.com"));

            assert!(mgr_clone.deliver_stream_start(
                "node-1",
                request_id,
                200,
                vec![("content-type".to_string(), "text/event-stream".to_string())],
            ));
            mgr_clone.deliver_stream_chunk("node-1", request_id, b"hello".to_vec());
            mgr_clone.deliver_stream_end("node-1", request_id);
        });

        let response = mgr
            .send_proxy_request(
                "node-1",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "req-1".to_string(),
                    service_id: "svc-1".to_string(),
                    service_slug: "demo".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    method: "GET".to_string(),
                    path: "/stream".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: None,
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
            .expect("streaming response");

        match response {
            ProxyResponseType::Streaming(mut stream) => {
                match stream.recv().await {
                    Some(StreamChunk::Start { status, .. }) => assert_eq!(status, 200),
                    other => panic!("expected stream start, got {other:?}"),
                }
                match stream.recv().await {
                    Some(StreamChunk::Data(bytes)) => assert_eq!(bytes, b"hello".to_vec()),
                    other => panic!("expected stream data, got {other:?}"),
                }
                assert!(matches!(stream.recv().await, Some(StreamChunk::End)));
            }
            ProxyResponseType::Complete(_) => panic!("expected streaming response"),
        }

        responder.await.expect("responder task");
    }

    #[tokio::test]
    async fn proxy_timeout_is_classified_after_dispatch() {
        let mgr = NodeWsManager::new(0, 100);
        let (tx, _rx) = mpsc::channel(256);
        mgr.register_connection("node-timeout", tx);

        let failure = match mgr
            .send_proxy_request_classified(
                "node-timeout",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "req-timeout".to_string(),
                    service_id: "svc-1".to_string(),
                    service_slug: "demo".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    method: "POST".to_string(),
                    path: "/executions".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: Some(b"{}".to_vec()),
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
        {
            Ok(_) => panic!("request without a node response must time out"),
            Err(failure) => failure,
        };

        assert!(failure.dispatched);
        assert!(matches!(failure.error, AppError::NodeProxyTimeout));
    }

    #[tokio::test]
    async fn disconnected_node_is_classified_before_dispatch() {
        let mgr = NodeWsManager::new(30, 100);
        let failure = match mgr
            .send_proxy_request_classified(
                "node-missing",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "req-not-dispatched".to_string(),
                    service_id: "svc-1".to_string(),
                    service_slug: "demo".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    method: "POST".to_string(),
                    path: "/executions".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: Some(b"{}".to_vec()),
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
        {
            Ok(_) => panic!("disconnected node must reject before dispatch"),
            Err(failure) => failure,
        };

        assert!(!failure.dispatched);
        assert!(matches!(failure.error, AppError::NodeOffline(_)));
    }

    #[tokio::test]
    async fn send_proxy_request_drops_stream_when_buffer_fills() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let mgr_clone = mgr.clone();
        let responder = tokio::spawn(async move {
            let Some(NodeOutboundMessage::Text(msg)) = rx.recv().await else {
                panic!("expected outbound proxy request");
            };
            let parsed: Value = serde_json::from_str(&msg).expect("valid json");
            let request_id = parsed["request_id"].as_str().expect("request id");

            assert!(mgr_clone.deliver_stream_start(
                "node-1",
                request_id,
                200,
                vec![("content-type".to_string(), "text/event-stream".to_string())],
            ));

            for index in 0..STREAM_BUFFER_CAPACITY {
                mgr_clone.deliver_stream_chunk("node-1", request_id, vec![index as u8]);
            }
            mgr_clone.deliver_stream_end("node-1", request_id);
        });

        let response = mgr
            .send_proxy_request(
                "node-1",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "req-buffer".to_string(),
                    service_id: "svc-1".to_string(),
                    service_slug: "demo".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    method: "GET".to_string(),
                    path: "/stream".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: None,
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
            .expect("streaming response");

        match response {
            ProxyResponseType::Streaming(mut stream) => {
                assert!(matches!(
                    stream.recv().await,
                    Some(StreamChunk::Start { status: 200, .. })
                ));

                let mut data_chunks = 0usize;
                while let Some(chunk) = stream.recv().await {
                    match chunk {
                        StreamChunk::Data(_) => data_chunks += 1,
                        other => panic!("expected data chunk after start, got {other:?}"),
                    }
                }

                assert_eq!(data_chunks, STREAM_BUFFER_CAPACITY - 1);
            }
            ProxyResponseType::Complete(_) => panic!("expected streaming response"),
        }

        responder.await.expect("responder task");
    }

    #[tokio::test]
    async fn retryable_proxy_error_without_reason_is_returned_as_node_offline() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let mgr_clone = mgr.clone();
        let responder = tokio::spawn(async move {
            let Some(NodeOutboundMessage::Text(msg)) = rx.recv().await else {
                panic!("expected outbound proxy request");
            };
            let parsed: Value = serde_json::from_str(&msg).expect("valid json");
            let request_id = parsed["request_id"].as_str().expect("request id");

            mgr_clone.deliver_proxy_error(
                "node-1",
                request_id,
                "Transient downstream failure",
                502,
                true,
                None,
            );
        });

        let failure = match mgr
            .send_proxy_request_classified(
                "node-1",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "req-2".to_string(),
                    service_id: "svc-1".to_string(),
                    service_slug: "demo".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    method: "GET".to_string(),
                    path: "/models".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: None,
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
        {
            Ok(_) => panic!("retryable node proxy error should trigger fallback"),
            Err(err) => err,
        };

        assert!(failure.dispatched);
        assert!(matches!(
            failure.error,
            AppError::NodeOffline(message)
                if message.contains("Transient downstream failure")
        ));

        responder.await.expect("responder task");
    }

    #[tokio::test]
    async fn retryable_proxy_error_with_credential_missing_reason_maps_to_credential_missing() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let mgr_clone = mgr.clone();
        let responder = tokio::spawn(async move {
            let Some(NodeOutboundMessage::Text(msg)) = rx.recv().await else {
                panic!("expected outbound proxy request");
            };
            let parsed: Value = serde_json::from_str(&msg).expect("valid json");
            let request_id = parsed["request_id"].as_str().expect("request id");

            mgr_clone.deliver_proxy_error(
                "node-1",
                request_id,
                "No credentials configured for service 'demo'",
                502,
                true,
                Some("credential_missing"),
            );
        });

        let failure = match mgr
            .send_proxy_request_classified(
                "node-1",
                NodeProxyRequest {
                    target_id: None,
                    request_id: "req-cred-missing".to_string(),
                    service_id: "svc-1".to_string(),
                    service_slug: "demo".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    method: "GET".to_string(),
                    path: "/models".into(),
                    query: None,
                    headers: (vec![]).into(),
                    body: None,
                },
                None,
                billing_egress_permit(crate::services::billing::BillingIngress::Proxy),
            )
            .await
        {
            Ok(_) => panic!("credential_missing proxy error should surface as credential missing"),
            Err(failure) => failure,
        };

        assert!(!failure.dispatched);
        assert!(matches!(
            failure.error,
            AppError::NodeCredentialMissing(message)
                if message.contains("No credentials configured for service 'demo'")
        ));

        responder.await.expect("responder task");
    }

    #[tokio::test]
    async fn disconnect_connection_sends_close_frame() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        assert!(
            mgr.disconnect_connection("node-1", 4000, "admin disconnected node")
                .await
        );
        assert!(!mgr.is_connected("node-1"));

        match rx.recv().await {
            Some(NodeOutboundMessage::Close { code, reason }) => {
                assert_eq!(code, 4000);
                assert_eq!(reason, "admin disconnected node");
            }
            other => panic!("expected close message, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn disconnect_connection_closes_active_ssh_tunnels() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let open = tokio::spawn({
            let mgr = Arc::clone(&mgr);
            async move {
                mgr.open_ssh_tunnel(
                    "node-1",
                    NodeSshTunnelRequest {
                        session_id: "sess-disconnect".to_string(),
                        service_id: "svc-1".to_string(),
                        host: "ssh.internal".to_string(),
                        port: 22,
                    },
                    None,
                    billing_egress_permit(crate::services::billing::BillingIngress::SshTunnel),
                )
                .await
            }
        });

        let outbound = rx.recv().await.expect("open message");
        match outbound {
            NodeOutboundMessage::Text(text) => {
                let json: Value = serde_json::from_str(&text).expect("json");
                assert_eq!(json["type"], "ssh_tunnel_open");
                assert_eq!(json["session_id"], "sess-disconnect");
            }
            other => panic!("unexpected outbound message: {other:?}"),
        }

        assert!(mgr.deliver_ssh_tunnel_opened("node-1", "sess-disconnect"));
        let mut tunnel_rx = open.await.expect("join").expect("open tunnel");

        assert!(
            mgr.disconnect_connection("node-1", 4001, "forced disconnect")
                .await
        );

        assert!(tunnel_rx.recv().await.is_none());
        match rx.recv().await {
            Some(NodeOutboundMessage::Close { code, reason }) => {
                assert_eq!(code, 4001);
                assert_eq!(reason, "forced disconnect");
            }
            other => panic!("expected close message, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn open_ssh_tunnel_delivers_data_and_close() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let open = tokio::spawn({
            let mgr = Arc::clone(&mgr);
            async move {
                mgr.open_ssh_tunnel(
                    "node-1",
                    NodeSshTunnelRequest {
                        session_id: "sess-1".to_string(),
                        service_id: "svc-1".to_string(),
                        host: "ssh.internal".to_string(),
                        port: 22,
                    },
                    None,
                    billing_egress_permit(crate::services::billing::BillingIngress::SshTunnel),
                )
                .await
            }
        });

        let outbound = rx.recv().await.expect("open message");
        match outbound {
            NodeOutboundMessage::Text(text) => {
                let json: Value = serde_json::from_str(&text).expect("json");
                assert_eq!(json["type"], "ssh_tunnel_open");
                assert_eq!(json["session_id"], "sess-1");
            }
            other => panic!("unexpected outbound message: {other:?}"),
        }

        assert!(mgr.deliver_ssh_tunnel_opened("node-1", "sess-1"));
        let mut tunnel_rx = open.await.expect("join").expect("open tunnel");

        mgr.deliver_ssh_tunnel_data("node-1", "sess-1", b"hello".to_vec());
        match tunnel_rx.recv().await.expect("data") {
            SshTunnelChunk::Data(bytes) => assert_eq!(bytes, b"hello"),
            other => panic!("unexpected ssh tunnel chunk: {other:?}"),
        }

        mgr.deliver_ssh_tunnel_closed("node-1", "sess-1", Some("done".to_string()));
        match tunnel_rx.recv().await.expect("close") {
            SshTunnelChunk::Closed(Some(error)) => assert_eq!(error, "done"),
            other => panic!("unexpected close chunk: {other:?}"),
        }
    }

    #[tokio::test]
    async fn open_ssh_tunnel_includes_hmac_fields_when_secret_present() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);
        let signing_secret = vec![0xabu8; 32];

        let open = tokio::spawn({
            let mgr = Arc::clone(&mgr);
            let signing_secret = signing_secret.clone();
            async move {
                mgr.open_ssh_tunnel(
                    "node-1",
                    NodeSshTunnelRequest {
                        session_id: "sess-signed".to_string(),
                        service_id: "svc-1".to_string(),
                        host: "ssh.internal".to_string(),
                        port: 22,
                    },
                    Some(&signing_secret),
                    billing_egress_permit(crate::services::billing::BillingIngress::SshTunnel),
                )
                .await
            }
        });

        let outbound = rx.recv().await.expect("open message");
        match outbound {
            NodeOutboundMessage::Text(text) => {
                let json: Value = serde_json::from_str(&text).expect("json");
                assert_eq!(json["type"], "ssh_tunnel_open");
                assert_eq!(json["session_id"], "sess-signed");
                let timestamp = json["timestamp"].as_str().expect("timestamp");
                let nonce = json["nonce"].as_str().expect("nonce");
                let signature = json["signature"].as_str().expect("signature");
                assert_eq!(
                    signature,
                    compute_ssh_tunnel_hmac_signature(
                        &signing_secret,
                        timestamp,
                        nonce,
                        "sess-signed",
                        "svc-1",
                        "ssh.internal",
                        22,
                    )
                );
            }
            other => panic!("unexpected outbound message: {other:?}"),
        }

        assert!(mgr.deliver_ssh_tunnel_opened("node-1", "sess-signed"));
        let mut tunnel_rx = open.await.expect("join").expect("open tunnel");
        mgr.deliver_ssh_tunnel_closed("node-1", "sess-signed", None);
        match tunnel_rx.recv().await.expect("close") {
            SshTunnelChunk::Closed(None) => {}
            other => panic!("unexpected close chunk: {other:?}"),
        }
    }

    #[tokio::test]
    async fn aborting_cert_ssh_exec_sends_cancel_and_cleans_pending_state() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let exec = tokio::spawn({
            let mgr = Arc::clone(&mgr);
            async move {
                mgr.exec_ssh_command_prepared(
                    "node-1",
                    NodeSshExecRequest {
                        request_id: "exec-cert-cancel".to_string(),
                        host: "ssh.internal".to_string(),
                        port: 22,
                        principal: "deploy".to_string(),
                        private_key_pem: ("private-key".to_string()).into(),
                        certificate_openssh: "certificate".to_string(),
                        command: "sleep 30".to_string(),
                        timeout_secs: 30,
                    },
                    None,
                    None,
                    billing_egress_permit(crate::services::billing::BillingIngress::SshExec),
                )
                .await
            }
        });

        let open = rx.recv().await.expect("exec open frame");
        let NodeOutboundMessage::Text(open) = open else {
            panic!("expected text exec open frame");
        };
        let open: Value = serde_json::from_str(&open).expect("exec open json");
        assert_eq!(open["type"], "ssh_exec");

        exec.abort();
        let _ = exec.await;

        let cancel = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("cancel frame timeout")
            .expect("cancel frame");
        let NodeOutboundMessage::Text(cancel) = cancel else {
            panic!("expected text exec cancel frame");
        };
        let cancel: Value = serde_json::from_str(&cancel).expect("exec cancel json");
        assert_eq!(cancel["type"], "ssh_exec_cancel");
        assert_eq!(cancel["request_id"], "exec-cert-cancel");

        let conn = mgr.connections.get("node-1").expect("node connection");
        assert!(!conn.ssh_exec_requests.contains_key("exec-cert-cancel"));
        assert!(!conn.ssh_node_exec_streams.contains_key("exec-cert-cancel"));
    }

    #[tokio::test]
    async fn aborting_node_key_ssh_exec_sends_cancel_and_cleans_pending_state() {
        let mgr = Arc::new(NodeWsManager::new(30, 100));
        let (tx, mut rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);

        let exec = tokio::spawn({
            let mgr = Arc::clone(&mgr);
            async move {
                mgr.exec_ssh_node_key_command_prepared(
                    "node-1",
                    NodeSshNodeKeyExecRequest {
                        request_id: "exec-node-key-cancel".to_string(),
                        service_slug: "server".to_string(),
                        principal: "deploy".to_string(),
                        command: "sleep 30".to_string(),
                        timeout_secs: 30,
                        target_host: Some("ssh.internal".to_string()),
                        target_port: Some(22),
                        host_key_sha256: None,
                    },
                    None,
                    None,
                    billing_egress_permit(crate::services::billing::BillingIngress::SshExec),
                )
                .await
            }
        });

        let open = rx.recv().await.expect("exec open frame");
        let NodeOutboundMessage::Text(open) = open else {
            panic!("expected text exec open frame");
        };
        let open: Value = serde_json::from_str(&open).expect("exec open json");
        assert_eq!(open["type"], "ssh_node_exec_open");

        exec.abort();
        let _ = exec.await;

        let cancel = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("cancel frame timeout")
            .expect("cancel frame");
        let NodeOutboundMessage::Text(cancel) = cancel else {
            panic!("expected text exec cancel frame");
        };
        let cancel: Value = serde_json::from_str(&cancel).expect("exec cancel json");
        assert_eq!(cancel["type"], "ssh_exec_cancel");
        assert_eq!(cancel["request_id"], "exec-node-key-cancel");

        let conn = mgr.connections.get("node-1").expect("node connection");
        assert!(!conn.ssh_exec_requests.contains_key("exec-node-key-cancel"));
        assert!(
            !conn
                .ssh_node_exec_streams
                .contains_key("exec-node-key-cancel")
        );
    }

    #[test]
    fn connection_reservation_is_atomic_and_spans_socket_lifetime() {
        let mgr = Arc::new(NodeWsManager::new(30, 1));
        assert_eq!(mgr.total_connection_count(), 0);

        let reservation = mgr.try_reserve_connection().expect("first reservation");
        assert_eq!(mgr.total_connection_count(), 1);
        assert!(mgr.try_reserve_connection().is_none());

        let (tx, _rx) = mpsc::channel(256);
        mgr.register_connection("node-1", tx);
        assert_eq!(mgr.total_connection_count(), 1);

        mgr.unregister_connection("node-1");
        assert_eq!(mgr.total_connection_count(), 1);
        drop(reservation);
        assert_eq!(mgr.total_connection_count(), 0);
        assert!(mgr.try_reserve_connection().is_some());
    }

    #[test]
    fn max_connections_returns_configured_value() {
        let mgr = NodeWsManager::new(30, 42);
        assert_eq!(mgr.max_connections(), 42);
    }

    #[test]
    fn credential_update_fails_for_disconnected_node() {
        let mgr = NodeWsManager::new(30, 100);
        let params = CredentialUpdateParams {
            version: None,
            target_revision: None,
            service_slug: "openai".to_string(),
            injection_method: "bearer".to_string(),
            header_name: Some("Authorization".to_string()),
            header_value: Some(zeroize::Zeroizing::new("Bearer sk-test".to_string())),
            param_name: None,
            param_value: None,
            target_url: None,
        };
        let err = mgr
            .send_credential_update("unknown-node", &params)
            .expect_err("should fail for disconnected node");
        assert!(matches!(err, AppError::NodeOffline(_)));
    }

    #[tokio::test]
    async fn node_endpoint_2126_transport_gates_metadata_on_the_live_connection() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(4);
        mgr.register_connection("node", tx);
        let params = CredentialUpdateParams {
            version: None,
            service_slug: "monitor".into(),
            injection_method: "target_url".into(),
            header_name: None,
            header_value: None,
            param_name: None,
            param_value: None,
            target_url: Some("http://new-monitor".into()),
            target_revision: Some(1),
        };
        for (target, ack) in [(false, false), (false, true), (true, false)] {
            mgr.record_capabilities(
                "node",
                &NodeCapabilitiesMsg {
                    credential_target_update_v1: target,
                    credential_ack_correlation: ack,
                    ..Default::default()
                },
            );
            assert!(mgr.send_credential_update("node", &params).is_err());
            assert!(
                mgr.send_credential_update_and_wait("node", &params, Duration::from_millis(5))
                    .await
                    .is_err()
            );
            assert!(rx.try_recv().is_err());
            assert!(
                mgr.connections
                    .get("node")
                    .unwrap()
                    .credential_acks
                    .is_empty()
            );
        }
        mgr.record_capabilities(
            "node",
            &NodeCapabilitiesMsg {
                credential_target_update_v1: true,
                credential_ack_correlation: true,
                ..Default::default()
            },
        );
        mgr.send_credential_update("node", &params).unwrap();
        let NodeOutboundMessage::Text(frame) = rx.recv().await.unwrap() else {
            panic!("expected metadata frame")
        };
        let frame: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(frame["target_revision"], 1);
        assert!(frame.get("header_value").is_none());
    }

    #[test]
    fn credential_remove_fails_for_disconnected_node() {
        let mgr = NodeWsManager::new(30, 100);
        let err = mgr
            .send_credential_remove("unknown-node", "openai")
            .expect_err("should fail for disconnected node");
        assert!(matches!(err, AppError::NodeOffline(_)));
    }

    #[test]
    fn capability_recording_and_querying() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, _rx) = mpsc::channel(256);
        mgr.register_connection("node-cap", tx);

        assert!(!mgr.supports_credential_ack_correlation("node-cap"));

        mgr.record_capabilities(
            "node-cap",
            &NodeCapabilitiesMsg {
                machine: None,
                http_signature_v2: false,
                proxy_upload_v1: false,
                http_cancellation: false,
                credential_ack_correlation: true,
                credential_target_update_v1: false,
                remote_credential_crypto_v1: true,
                machine_execution_approval_v1: false,
                proxy_max_body_size: None,
            },
        );
        assert!(mgr.supports_credential_ack_correlation("node-cap"));
        assert!(mgr.supports_remote_credential_crypto("node-cap"));

        assert!(!mgr.supports_credential_ack_correlation("nonexistent"));
        assert!(!mgr.supports_remote_credential_crypto("nonexistent"));
    }

    #[test]
    fn remote_credential_crypto_capability_defaults_false() {
        let msg: NodeCapabilitiesMsg = serde_json::from_str("{}").expect("empty caps");
        assert!(!msg.remote_credential_crypto_v1);

        let mgr = NodeWsManager::new(30, 100);
        let (tx, _rx) = mpsc::channel(256);
        mgr.register_connection("node-rci", tx);

        assert!(!mgr.supports_remote_credential_crypto("node-rci"));
        mgr.record_capabilities(
            "node-rci",
            &NodeCapabilitiesMsg {
                machine: None,
                http_signature_v2: false,
                proxy_upload_v1: false,
                http_cancellation: false,
                remote_credential_crypto_v1: true,
                machine_execution_approval_v1: false,
                ..NodeCapabilitiesMsg::default()
            },
        );
        assert!(mgr.supports_remote_credential_crypto("node-rci"));
    }

    #[test]
    fn pending_credential_ciphertext_params_debug_redacts_material() {
        let params = PendingCredentialCiphertextParams {
            pending_id: "pending-1",
            version: "v1",
            admin_pubkey: "admin-pubkey-secret",
            nonce: "nonce-secret",
            ciphertext: "ciphertext-secret",
        };

        let debug = format!("{params:?}");

        assert!(debug.contains("pending-1"));
        assert!(debug.contains("v1"));
        assert!(!debug.contains("admin-pubkey-secret"));
        assert!(!debug.contains("nonce-secret"));
        assert!(!debug.contains("ciphertext-secret"));
    }

    #[test]
    fn send_pending_credentials_available_uses_expected_frame_and_offline_outcomes() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(1);
        mgr.register_connection("node-pending", tx);

        mgr.send_pending_credentials_available("node-pending")
            .expect("send pending credential nudge");

        let NodeOutboundMessage::Text(json) = rx.try_recv().expect("outbound frame") else {
            panic!("expected text frame");
        };
        let value: Value = serde_json::from_str(&json).expect("json");
        assert_eq!(
            value,
            serde_json::json!({ "type": "pending_credentials_available" })
        );

        let err = mgr
            .send_pending_credentials_available("unknown-node")
            .expect_err("disconnected node maps to offline");
        assert!(matches!(err, AppError::NodeOffline(_)));

        let full_mgr = NodeWsManager::new(30, 100);
        let (full_tx, _full_rx) = mpsc::channel(1);
        full_mgr.register_connection("node-full", full_tx);
        full_mgr
            .send_pending_credentials_available("node-full")
            .expect("first send fills buffer");
        let err = full_mgr
            .send_pending_credentials_available("node-full")
            .expect_err("full buffer maps to offline");
        assert!(matches!(err, AppError::NodeOffline(_)));
    }

    #[tokio::test]
    async fn send_pending_credential_ciphertext_uses_bounded_writer_and_expected_json() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, mut rx) = mpsc::channel(1);
        mgr.register_connection("node-rci", tx);
        let params = PendingCredentialCiphertextParams {
            pending_id: "pending-1",
            version: "v1",
            admin_pubkey: "admin-key",
            nonce: "nonce-value",
            ciphertext: "ciphertext-value",
        };

        mgr.send_pending_credential_ciphertext("node-rci", &params)
            .expect("send ciphertext");

        let NodeOutboundMessage::Text(json) = rx.recv().await.expect("outbound frame") else {
            panic!("expected text frame");
        };
        let value: Value = serde_json::from_str(&json).expect("json");
        assert_eq!(value["type"], "pending_credential_ciphertext");
        assert_eq!(value["pending_id"], "pending-1");
        assert_eq!(value["version"], "v1");
        assert_eq!(value["admin_pubkey"], "admin-key");
        assert_eq!(value["nonce"], "nonce-value");
        assert_eq!(value["ciphertext"], "ciphertext-value");
    }

    #[test]
    fn send_pending_credential_ciphertext_full_buffer_maps_offline() {
        let mgr = NodeWsManager::new(30, 100);
        let (tx, _rx) = mpsc::channel(1);
        mgr.register_connection("node-rci", tx);
        let params = PendingCredentialCiphertextParams {
            pending_id: "pending-1",
            version: "v1",
            admin_pubkey: "admin-key",
            nonce: "nonce-value",
            ciphertext: "ciphertext-value",
        };

        mgr.send_pending_credential_ciphertext("node-rci", &params)
            .expect("first send fills buffer");
        let err = mgr
            .send_pending_credential_ciphertext("node-rci", &params)
            .expect_err("full buffer maps to offline");

        assert!(matches!(err, AppError::NodeOffline(_)));
    }

    #[test]
    fn map_retryable_node_failure_distinguishes_credential_missing() {
        let err =
            map_retryable_node_failure("missing cred".to_string(), Some("credential_missing"));
        assert!(matches!(err, AppError::NodeCredentialMissing(_)));

        let err2 = map_retryable_node_failure("offline".to_string(), None);
        assert!(matches!(err2, AppError::NodeOffline(_)));

        let err3 = map_retryable_node_failure("other".to_string(), Some("other_reason"));
        assert!(matches!(err3, AppError::NodeOffline(_)));
    }
}

impl std::fmt::Debug for WsSshExec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsSshExec").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsWebTerminalOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsWebTerminalOpen").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsProxyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsProxyRequest").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsProxyOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsProxyOpen").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsSshTunnelData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsSshTunnelData").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsProxyTextMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsProxyTextMsg").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsProxyBinaryMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsProxyBinaryMsg").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WsWebTerminalData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsWebTerminalData").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for NodeProxyResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeProxyResponse").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for StreamChunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamChunk").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for NodeOutboundMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeOutboundMessage")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod secret_formatting_tests {
    use super::*;
    #[test]
    fn proxy_ssh_and_stream_envelopes_never_debug_payloads() {
        let secret = "distinctive-node-header-private-key-ciphertext-89c4";
        let request = WsProxyRequest {
            target_id: None,
            signature_version: None,
            msg_type: "proxy_request",
            request_id: "request".into(),
            service_id: "service".into(),
            service_slug: "service".into(),
            base_url: format!("https://example.invalid/{secret}"),
            method: "POST".into(),
            path: secret.into(),
            query: Some(secret.into()),
            headers: SecretJson(serde_json::json!({"x-key":secret})),
            body: Some(secret.into()),
            timestamp: None,
            nonce: None,
            signature: Some(secret.into()),
        };
        assert!(!format!("{request:?}").contains(secret));
        assert!(
            crate::crypto::secret_json::to_secret_string(&request)
                .unwrap()
                .contains(secret)
        );
        let open = WsProxyOpen {
            msg_type: "ws_proxy_open",
            session_id: "session".into(),
            service_slug: "service".into(),
            base_url: "https://example.invalid".into(),
            path: "/".into(),
            query: Some(secret.into()),
            headers: SecretJson(serde_json::json!({"x-key":secret})),
            ws_frame_injections: vec![],
            timestamp: None,
            nonce: None,
            signature: None,
        };
        assert!(!format!("{open:?}").contains(secret));
        let ssh = WsSshExec {
            msg_type: "ssh_exec",
            request_id: "request".into(),
            host: "host".into(),
            port: 22,
            principal: "user".into(),
            auth_mode: "cert",
            private_key_pem: secret.to_owned().into(),
            certificate_openssh: secret.into(),
            command: secret.into(),
            timeout_secs: 10,
            timestamp: None,
            nonce: None,
            hmac: None,
        };
        assert!(!format!("{ssh:?}").contains(secret));
        let terminal = WsWebTerminalOpen {
            msg_type: "web_terminal_open",
            session_id: "session".into(),
            service_id: "service".into(),
            service_slug: "service".into(),
            auth_mode: "cert",
            host: "host".into(),
            port: 22,
            principal: "user".into(),
            private_key_pem: Some(secret.to_owned().into()),
            certificate_openssh: None,
            cols: 80,
            rows: 24,
            term: "xterm".into(),
            timestamp: None,
            nonce: None,
            hmac: None,
        };
        assert!(!format!("{terminal:?}").contains(secret));
        assert!(
            !format!("{:?}", NodeOutboundMessage::Text(secret.to_owned().into())).contains(secret)
        );
        assert!(!format!("{:?}", StreamChunk::Data(secret.as_bytes().to_vec())).contains(secret));
        assert!(
            !format!(
                "{:?}",
                NodeProxyResponse {
                    request_id: "request".into(),
                    status: 200,
                    headers: vec![("set-cookie".into(), secret.into())],
                    body: secret.as_bytes().to_vec()
                }
            )
            .contains(secret)
        );
    }
}

impl std::fmt::Debug for WsProxyResponseMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsProxyResponseMsg([REDACTED])")
    }
}

impl std::fmt::Debug for WsProxyResponseStartMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsProxyResponseStartMsg([REDACTED])")
    }
}

impl std::fmt::Debug for WsProxyResponseChunkMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsProxyResponseChunkMsg([REDACTED])")
    }
}

impl std::fmt::Debug for WsSshTunnelDataMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsSshTunnelDataMsg([REDACTED])")
    }
}

#[cfg(test)]
mod response_debug_tests {
    use super::*;
    #[test]
    fn arbitrary_response_headers_and_bodies_are_redacted() {
        let secret = "distinctive-response-cookie-body-18bed";
        let headers = serde_json::json!({"set-cookie": secret});
        let response = WsProxyResponseMsg {
            request_id: "request".into(),
            status: 200,
            headers: headers.clone(),
            body: Some(secret.into()),
        };
        let start = WsProxyResponseStartMsg {
            request_id: "request".into(),
            status: 200,
            headers,
        };
        let chunk = WsProxyResponseChunkMsg {
            request_id: "request".into(),
            data: Some(secret.into()),
        };
        for debug in [
            format!("{response:?}"),
            format!("{start:?}"),
            format!("{chunk:?}"),
        ] {
            assert!(!debug.contains(secret));
        }
    }
}

#[cfg(test)]
mod machine_approval_wire_tests {
    use super::*;
    // Exact main-era capability struct shape, frozen at c3c9445ee.
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct MainCapabilities {
        #[serde(default)]
        machine: Option<nyxid_machine::MachineProfile>,
        #[serde(default)]
        http_cancellation: bool,
        #[serde(default)]
        http_signature_v2: bool,
        #[serde(default)]
        proxy_upload_v1: bool,
        #[serde(default)]
        credential_ack_correlation: bool,
        #[serde(default)]
        credential_target_update_v1: bool,
        #[serde(default)]
        remote_credential_crypto_v1: bool,
        #[serde(default)]
        proxy_max_body_size: Option<usize>,
    }
    #[test]
    fn old_server_accepts_machine_approval_capability_and_new_reader_defaults_off() {
        let value =
            serde_json::json!({"http_signature_v2":true,"machine_execution_approval_v1":true});
        let old: MainCapabilities = serde_json::from_value(value.clone()).unwrap();
        assert!(old.http_signature_v2);
        let new: NodeCapabilitiesMsg = serde_json::from_value(value).unwrap();
        assert!(new.machine_execution_approval_v1);
        let absent: NodeCapabilitiesMsg =
            serde_json::from_value(serde_json::json!({"http_signature_v2":true})).unwrap();
        assert!(!absent.machine_execution_approval_v1);
    }
}

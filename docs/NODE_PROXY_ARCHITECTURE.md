# Node Proxy Architecture

## Overview

The Node Proxy feature separates NyxID's control plane from credential use.
Users can run lightweight credential nodes on their own infrastructure.
Credentials stay on the user's node. When a proxy request arrives, NyxID
routes it to that node through a WebSocket. The node injects credentials before
it forwards the request to the downstream service.

The backend can run multiple replicas. A node WebSocket belongs to one process,
but its fenced owner record lives on the `Node` document in MongoDB. Any
replica can find the owner and forward an operation through the private
inter-replica listener. The client does not need to connect to the owner.

This is an opt-in feature. Users without nodes continue using the existing proxy (credentials stored in NyxID). Users with nodes can selectively route specific services through their nodes while keeping others on NyxID.

For the WebSocket protocol specification, see [NODE_PROXY_PROTOCOL.md](NODE_PROXY_PROTOCOL.md). For end-user documentation, see [NODE_PROXY.md](NODE_PROXY.md) and [NYXID_NODE.md](NYXID_NODE.md).

## Architecture diagram

```text
                           public Service :3001
Client or ingress  +----------------------------------+
       |           |                                  |
       v           v                                  v
  replica B ingress handler                       replica A
       |           |                                  |
       |           +---- MongoDB owner lookup --------+
       |                                              |
       +---- HMAC-authenticated private request ------> NodeWsManager
                          :3002                         |
                                                        | WebSocket
                                                        v
                                                 credential node
                                                        |
                                                        v
                                              downstream service
```

If replica B also owns the socket, `NodeDispatch` calls its local
`NodeWsManager` directly. Direct and remote dispatch preserve the same response,
streaming, cancellation, timeout, and failover behavior.

---

## Node-managed endpoint migration

`node_target_service::Migration` handles endpoint-only edits from both `/keys/{id}` and `/endpoints/{id}` after their owner/org write checks. It also checks every affected service and node when an endpoint is shared. It never reads/decrypts the credential or changes the `UserService`, `UserApiKey` or binding IDs. Existing injection/node-change restrictions remain in place.

The node-side owner command is `nyxid node credentials set-url --service <slug> --url <url>`. It validates the URL locally, uses the owner's login to the node's server, and sends only `endpoint_url` for exactly one matching node-managed service. It makes no local config save; the revision-checked push is the local writer. `--url ""` requests the acknowledged clear described below. `credentials add` retains its existing local/interactive credential-replacement behavior without requiring an owner login.

The nonempty server `base_url` wins over the node's local fallback on HTTP and WebSocket proxy requests. The server commits a nonempty migration even if local sync cannot be confirmed. An additive `node_target_sync` result reports each service's metadata revision and `synced`, `offline`, `unsupported`, or `unconfirmed` status. Repeating the PUT retries sync; there is no background replay queue.

Sync reuses the clustered credential-update transport and correlated ack, with a distinct `injection_method: "target_url"`, an explicit `target_url`, and positive `target_revision`. No credential or injection-name/value fields are sent. Both `credential_target_update_v1` and `credential_ack_correlation` must be advertised by the live node connection; remote capability projections default false, and the socket owner checks again before sending. Old agents never receive this message, and old replicas remain compatible (they may still reject endpoint-only `/keys` edits during rollout).

The node edits only target metadata and reloads the live credential store; file-encrypted, keychain and OAuth credential fields stay intact. A monotonically increasing `node_target_revision` on the endpoint fences competing URL writes with MongoDB CAS. Reserving a revision is operational metadata; only committed configuration changes enter service history. The node persists the accepted revision with its credential config and rejects older messages. Explicit empty URLs require an acknowledged local clear before the fenced server write, preventing stale fallback after an offline migration or reordered push. If a later DB write fails, the previous nonempty server destination still wins. Existing local-only configurations and ordinary credential pushes retain their previous behavior.

The `node_managed_endpoint_updated` audit event contains the service ID, old/new hosts and sync status only. It contains no credential, URL path, query, or fragment. Changing the URL preserves identity-based grants but does not bypass exact execution-authority revalidation.

### Node-local destination binding

Each newly installed HTTP credential records a version 1 destination binding with its local file or keychain metadata. Each entry authorizes one scheme, host and effective port. A base path also restricts requests to that path and its descendants at a segment boundary. An HTTPS service uses WSS for WebSocket upgrades, and HTTP uses WS. Response streaming, signed streaming uploads and WebSocket handshakes use the same admission check. A target URL sync changes the routing hint. Only a local operator can replace the approved destinations with `nyxid node credentials rebind`.

The node verifies the frame and checks the resolved destination before accessing the credential in its in-memory snapshot. It checks the constructed wire URL again after path or query injection. Ordinary HTTP follows redirects within the original origin and approved path scope. A redirect outside either boundary is returned to the caller. Target-selected HTTP and Git uploads stop at the first redirect. Forwarded headers cannot override the transport's Host header. A destination mismatch returns HTTP 403 and code 8014 on servers that support it.

Records without a binding retain legacy routing until local setup or an explicit rebind. The node lists these as `legacy (unbound)`. Neither the first request nor a later server routing hint can establish local operator intent for those credentials. New pushed credentials with no target have an empty approved set and refuse use until locally bound. SSH node keys already store one destination per service and principal. Exec and terminal requests check their host and port against that record before loading the private key. The configured host-key pin still applies.

| Server | Credential node | Enforcement |
|---|---|---|
| Current | Current | The node advertises `destination_binding_v1` on authentication. The socket owner acknowledges it and selects ordinary HTTP signature v3 and SSH node-key exec signature v2. The node requires those versions on this connection. Selected HTTP, streaming uploads, WebSocket opens and terminal opens use their existing signed destination fields. Local bindings apply on every route. |
| Earlier | Current | The node accepts the earlier frame format and enforces local bindings. The ordinary HTTP signature covers method, path, query and body. Its service and base come from the frame. Selected HTTP and signed WebSocket opens also authenticate their destination. SSH checks the supplied target hints against its stored endpoint. |
| Current | Earlier | The server sends the earlier wire format. The node enforces the protections in its release, including its local SSH target. |
| Earlier | Earlier | Both peers use their existing protocol. |

The ingress replica prepares the legacy and destination-bound signatures. The socket owner chooses the negotiated version for that exact connection. During a mixed-server rollout, an older ingress lacks the additional signature required by a negotiated socket. That request is refused before dispatch. If the node connects to an older socket owner, the connection uses legacy frames with node-local binding checks. Rollback to an earlier node binary removes enforcement of HTTP credential bindings.

### Ordinary credential delivery generations

Ordinary `credential_update` and `credential_remove` frames include
`credential_id` (a stable delivery-slot UUID) and `credential_generation` (a
positive integer). The slot identifies one node and service slug, survives
removal, and does not reset when the backing external key changes. It is
separate from `UserApiKey.credential_epoch`: background OAuth refreshes advance
delivery generations without changing the approval epoch. `target_url` revisions
and encrypted pending-credential enrollment use their existing protocols.

The node saves a high-water mark for each service/slot alongside its credential
configuration, including removal tombstones. A lower generation is ignored; an
equal generation may be reapplied. Successful acknowledgements echo the slot
and generation now held. The atomic config save and live-store publication
precede the acknowledgement; an error does not advance the held generation.
For keychain storage, a separate admission fence is saved before changing the
vault. A crash between the vault and config writes cannot admit an older frame;
a retry at the fenced generation completes the write before acknowledging it.
On restart, unfinished keychain entries remain unavailable while the node
reconnects. An unversioned full update from an older server may also repair the
entry; completed high-water marks are retained. Agent store mutations and live
reloads are serialized. Local OAuth refresh applies its provider result onto
fresh configuration only while that credential's authority/generation still
matches its pre-request snapshot; it cannot restore an old whole-config copy.

The `node_credential_desired` collection contains identifiers, generations and
claim/retry metadata only. A scoped replacement suppresses any obsolete pending
intent on an excluded slot; an older acknowledgement cannot re-enable it.
Deleted nodes retire their pending work without recording a receipt. Material,
key-status and routing changes advance desired generations in the same
service-history transaction, including routine refreshes; usage touches do not.
Delivery reads current committed material and generation in one snapshot; it
never replays a stored frame. Request pushes remain tracked work during graceful
drain. A five-second background pass first reads at most 64 due slots using the
`(pending, retry_at)` index. An idle pass costs one read and no lease writes.
Nonempty passes acquire the renewable `node:credential-delivery` lease; each
slot has an exact claim with a 30-second expiry and rechecks its due time.

Known-offline destinations are checked through cluster session ownership before
decryption. Offline retries back off from 30 seconds to 10 minutes; other
transient delivery failures back off from 5 seconds to 60 seconds. A new desired
generation or reconnect resets the delay. Reconnect wakes pending and legacy
unconfirmed/unsupported slots, without overriding a live claim or strict
preparation. A separate scheduling revision prevents an older completion from
erasing that reconnect wake-up. Completion scheduling is fenced by the captured
generation and scheduling revision, and claim release by the exact claim token.

States that need a source or capability change leave the timer queue:

| Stored `parked_reason` | Re-armed by |
| --- | --- |
| `service_disabled` | A watched service write, including `is_active: true`. |
| `key_inactive` | A watched key write, including `status: active`, or a watched service write. |
| `sent_unconfirmed` | Reconnect or a new desired generation; `sent_unconfirmed_generation` records queue success separately from acknowledgement. |
| `acknowledgement_unsupported` | Reconnect after an agent upgrade, or a new desired generation; an unchanged legacy node parks again without sending a removal. |

The pass stops claiming when drain starts and releases its exact lease after
the admitted unit finishes. A killed sender leaves its unacknowledged intent
and claim expiry for a survivor.

Strict `PUT /keys` delivery retains the acknowledgement-before-routing boundary.
The early material save gates retry in its own transaction, before routing/auth
fields are ready. A preparation then reserves a generation before sending, and
reconciliation reads committed state after the caller finishes its writes. If the caller dies, the
preparation expires after 120 seconds and recovery advances the generation
before sending committed state. Speculative credential material is never saved
in the desired record. Credentials held only on a node cannot be reconstructed
from server metadata.

Current older nodes ignore the additive fields and continue to acknowledge by
request ID. They receive retries but cannot reject a delayed older frame. Each
retry resolves current material; an older frame already in flight can still
arrive late on such a node. Agents without correlated acknowledgements keep
queue-only updates: one successful send per change or reconnect, recorded as
sent but unconfirmed, with no timer resend. Unsupported removal is parked and
remains an upgrade/manual-cleanup case. New nodes still apply unversioned frames from
old servers and retain their saved high-water marks. Ordering protection
requires upgraded writers and the socket-owning server as well as the node;
old servers do not create durable intents and can strip additive routing
metadata. Rolling back the server requires no data change: old code ignores
the new collection, and retries resume when the new worker returns. Existing
node stores without a generation map load it as empty (generation zero).

## MongoDB Models

### Node (collection: `nodes`)

Represents a registered node instance owned by a user.

```rust
// File: nyxid-core/src/models/node.rs

pub const COLLECTION_NAME: &str = "nodes";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeMetadata {
    pub agent_version: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub ip_address: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NodeMetrics {
    pub total_requests: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub avg_latency_ms: f64,
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Node {
    #[serde(rename = "_id")]
    pub id: String,                    // UUID v4
    pub user_id: String,
    pub name: String,                  // User-given name, e.g. "home-server"
    pub status: NodeStatus,            // Online | Offline | Draining
    pub auth_token_hash: String,       // SHA-256 hash of the node's auth token
    pub signing_secret_hash: String,   // SHA-256 hash of the HMAC signing secret
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub connected_at: Option<DateTime<Utc>>,
    pub connection_owner: Option<NodeConnectionOwner>,
    pub metadata: Option<NodeMetadata>,
    #[serde(default)]
    pub metrics: NodeMetrics,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
```

`NodeConnectionOwner` contains `instance_name`, `generation_id`,
`connection_id`, `internal_base_url`, `claimed_at`, `renewed_at`, `expires_at`,
`capabilities`, and `capabilities_resolved`. `generation_id` changes on every backend
process start. `connection_id` changes on every socket connection. Every
renewal, release, capability update, and dispatch fence matches both values, so
an old process or socket cannot change its replacement.

### NodeServiceBinding (collection: `node_service_bindings`)

A connection stores its primary node in `UserService.node_id`. Active bindings
for the same owner and catalog supply fallback and credential fan-out targets.
Fan-out checks the requested owner's write authority before reading its connections
or bindings. An organization scope authorizes concrete connection IDs for that
catalog; a catalog ID alone does not satisfy the scope. Each different node owner
requires its own write authority. Transfer invalidates every active pending
credential enrollment containing that node, including secondary fan-out targets;
deletion removes those enrollments atomically with node retirement. Completed
credential writes on other targets remain intact; stale ciphertext cannot finish
a retired enrollment.

Creating a catalog connection on a node or explicitly setting its node through
either PUT or the assistant route action ensures an active binding for the node
and catalog. When another owner already holds that binding, the connection saves
its own primary and priority and leaves the existing owner's binding untouched.
A move, clear or disconnect deactivates the connection owner's previous
binding when the last active connection for that owner and catalog leaves the
node. The connection change and these binding writes commit together. Pending
authorization cleanup applies the same rule when its conditional revoke wins.

New bindings start at priority zero. Existing bindings retain their priority.
Editing the connection priority changes the connection alone. Owners manage
additional fallback nodes and their ordering through the binding endpoints.

```rust
// File: nyxid-core/src/models/node_service_binding.rs

pub const COLLECTION_NAME: &str = "node_service_bindings";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeServiceBinding {
    #[serde(rename = "_id")]
    pub id: String,                    // UUID v4
    pub node_id: String,
    pub user_id: String,
    pub service_id: String,
    pub is_active: bool,
    /// Lower value = higher priority (for multi-node failover)
    #[serde(default)]
    pub priority: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
```

### NodeRegistrationToken (collection: `node_registration_tokens`)

A registration token binds the target owner separately from the person who
issued it. Verify org-admin authority when minting. Fence the active owner
and issuer lifecycles in both transactions. Redemption uses the owner saved
in the token. The node's
`user_id` holds that polymorphic owner.

One-time tokens for registering new nodes. Created via the management API, consumed during WebSocket registration handshake.

```rust
// File: nyxid-core/src/models/node_registration_token.rs

pub const COLLECTION_NAME: &str = "node_registration_tokens";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeRegistrationToken {
    #[serde(rename = "_id")]
    pub id: String,                    // UUID v4
    pub user_id: String,
    pub token_hash: String,            // SHA-256 hash of the one-time token
    pub name: String,                  // Pre-assigned name for the node
    pub used: bool,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}
```

### MongoDB Indexes

```rust
// nodes
{ "user_id": 1, "name": 1 }               // unique
{ "user_id": 1, "is_active": 1 }
{ "auth_token_hash": 1 }
{ "connection_owner.expires_at": 1 }

// node_service_bindings
{ "node_id": 1, "service_id": 1 }         // unique
{ "user_id": 1, "service_id": 1, "is_active": 1 }
{ "node_id": 1, "is_active": 1 }

// node_registration_tokens
{ "token_hash": 1 }
{ "expires_at": 1 }                        // TTL index (auto-cleanup)
```

---

## Backend Services

### node_service (`backend/src/services/node_service.rs`)

Core CRUD and lifecycle operations for nodes.

```rust
/// Create a one-time registration token for a new node.
/// Returns (token_id, raw_token). The raw token is shown once and never stored.
pub async fn create_registration_token(
    db: &mongodb::Database,
    user_id: &str,
    name: &str,
    max_nodes_per_user: u32,
    ttl_secs: i64,
) -> AppResult<(String, String)>;

/// Consume a registration token and create a new Node record.
/// Returns (Node, raw_auth_token, raw_signing_secret). Called during WebSocket registration.
pub async fn register_node(
    db: &mongodb::Database,
    raw_token: &str,
    metadata: Option<NodeMetadata>,
) -> AppResult<(Node, String, String)>;

/// Get a single node by ID, verifying ownership.
pub async fn get_node(
    db: &mongodb::Database,
    user_id: &str,
    node_id: &str,
) -> AppResult<Node>;

/// List all nodes for a user.
pub async fn list_user_nodes(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<Vec<Node>>;

/// Soft-delete a node. Closes WebSocket if connected.
pub async fn delete_node(
    db: &mongodb::Database,
    user_id: &str,
    node_id: &str,
) -> AppResult<()>;

/// Update last_heartbeat_at and optionally metadata.
pub async fn update_heartbeat(
    db: &mongodb::Database,
    node_id: &str,
    metadata: Option<NodeMetadata>,
) -> AppResult<()>;

/// Set node status (Online | Offline | Draining).
pub async fn set_node_status(
    db: &mongodb::Database,
    node_id: &str,
    status: NodeStatus,
) -> AppResult<()>;

/// Rotate the node's auth token and signing secret. Invalidates old values immediately.
/// Returns (new_raw_auth_token, new_raw_signing_secret).
pub async fn rotate_auth_token(
    db: &mongodb::Database,
    user_id: &str,
    node_id: &str,
) -> AppResult<(String, String)>;

/// Validate a raw auth token. Returns the Node if valid.
pub async fn validate_auth_token(
    db: &mongodb::Database,
    raw_token: &str,
) -> AppResult<Node>;

// --- Binding operations ---

/// Create a service binding for a node.
pub async fn create_binding(
    db: &mongodb::Database,
    user_id: &str,
    node_id: &str,
    service_id: &str,
) -> AppResult<NodeServiceBinding>;

/// List all bindings for a node.
pub async fn list_bindings(
    db: &mongodb::Database,
    user_id: &str,
    node_id: &str,
) -> AppResult<Vec<NodeServiceBinding>>;

/// Delete a binding.
pub async fn delete_binding(
    db: &mongodb::Database,
    user_id: &str,
    binding_id: &str,
) -> AppResult<()>;

/// Update a binding's priority.
pub async fn update_binding_priority(
    db: &mongodb::Database,
    user_id: &str,
    binding_id: &str,
    priority: i32,
) -> AppResult<()>;
```

### node_routing_service (`backend/src/services/node_routing_service.rs`)

Routing decision logic: should a proxy request go through a user's node or through NyxID's standard proxy?

```rust
/// Result of a routing decision.
pub struct NodeRoute {
    pub node_id: String,
    /// Ordered list of fallback node IDs (for failover)
    pub fallback_node_ids: Vec<String>,
}

/// Check if a user has a node binding for this service.
/// Returns Some(NodeRoute) if the user has an active binding to an active,
/// node with an unexpired owner lease. Returns None to fall through to the
/// standard proxy.
///
/// Selection logic:
/// 1. Find active bindings for (user_id, service_id) ordered by priority
/// 2. Batch-fetch the corresponding nodes
/// 3. Filter to active nodes with an unexpired connection_owner lease
/// 4. Skip unhealthy nodes (>50% error rate with >10 samples)
/// 5. Return first viable node as primary, rest as fallbacks
/// 6. Return None if no connected node found
pub async fn resolve_node_route(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
) -> AppResult<Option<NodeRoute>>;
```

Routing never uses another replica's local connection map. Node status and
`is_connected` responses use the same owner lease check. An expired owner is
offline even if `Node.status` has not yet been updated by the cleanup sweep.

### node_ws_manager (`backend/src/services/node_ws_manager.rs`)

Process-local WebSocket connection pool. It manages sockets owned by this
process and correlates their responses. `NodeWsManager` is not the cluster
connectivity registry. `Node.connection_owner` is that registry, and
`NodeDispatch` resolves local and remote owners before it calls the manager.

```rust
/// Request sent to a node via WebSocket.
#[derive(Clone)]
pub struct NodeProxyRequest {
    pub request_id: String,
    pub service_id: String,
    pub service_slug: String,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// Response received from a node via WebSocket.
pub struct NodeProxyResponse {
    pub request_id: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A pending proxy request that may receive a single response or a stream.
enum PendingRequest {
    /// Standard request/response
    OneShot(oneshot::Sender<NodeProxyResponse>),
    /// Streaming response: sends chunks through an mpsc channel
    Streaming(mpsc::UnboundedSender<StreamChunk>),
}

/// A chunk in a streaming response.
pub enum StreamChunk {
    Start { status: u16, headers: Vec<(String, String)> },
    Data(Vec<u8>),
    End,
    Error(String),
}

/// Handle for sending messages to a connected node.
struct NodeConnection {
    /// Bounded channel to send WS messages to the node's write task (capacity: 256).
    /// try_send treats full buffers as node offline.
    tx: mpsc::Sender<String>,
    /// Pending proxy request correlation map
    pending: Arc<DashMap<String, PendingRequest>>,
}

pub struct NodeWsManager {
    /// Active connections: node_id -> NodeConnection
    connections: DashMap<String, NodeConnection>,
    /// Proxy request timeout
    proxy_timeout_secs: u64,
}

impl NodeWsManager {
    pub fn new(proxy_timeout_secs: u64) -> Self;

    /// Register a new WebSocket connection for a node.
    pub fn register_connection(
        &self,
        node_id: &str,
    ) -> (mpsc::Sender<String>, Arc<DashMap<String, PendingRequest>>);

    /// Remove a node's connection (called on WS close).
    pub fn unregister_connection(&self, node_id: &str);

    /// Check if this process has the active WebSocket connection.
    pub fn is_connected(&self, node_id: &str) -> bool;

    /// Send a proxy request to a node and wait for the response.
    /// HMAC-signs the request if a signing secret is provided.
    /// Returns Err on timeout or if the node is not connected.
    pub async fn send_proxy_request(
        &self,
        node_id: &str,
        request: NodeProxyRequest,
        signing_secret: Option<&[u8]>,
    ) -> AppResult<NodeProxyResponse>;

    /// Send a heartbeat ping to a node. Non-blocking.
    pub fn send_heartbeat_ping(&self, node_id: &str) -> AppResult<()>;

    /// Get the IDs of all currently connected nodes.
    pub fn connected_node_ids(&self) -> Vec<String>;
}
```

### node dispatch

`NodeDispatch` is the common entry point for every node-bound operation. It
loads the current owner, checks its expiry and fence, then chooses a local call
or an authenticated request to the owner's internal URL. It retries owner
resolution once only when a fence rejection proves that the node did not
receive the operation.

The private listener supports three transport forms:

- Unary HTTP for SSH exec, credential update and removal pushes, and
  administrative disconnect.
- Streamed HTTP bodies for proxy responses, with no full-response buffer.
- One WebSocket per SSH tunnel, web terminal, or downstream WebSocket
  passthrough session.

The ingress replica computes the node request signature before forwarding.
Node signing secrets never cross the private listener. The owner acknowledges
dispatch only after its bounded node writer accepts the frame.

Once a node may have received an operation, an uncertain transport failure is
reported with `dispatched = true`. The proxy failover logic does not retry an
unsafe method in that state. Closing a remote response stream or duplex session
cancels the owner-side correlation entry and closes the corresponding node
operation.

**Streaming dispatch in the WS reader task (`node_ws.rs`):**

- `proxy_response` resolves the OneShot sender (non-streaming path)
- `proxy_response_start` upgrades the pending entry from OneShot to Streaming, sends `StreamChunk::Start`
- Binary chunk frames or legacy `proxy_response_chunk` JSON messages send `StreamChunk::Data` through the channel
- `proxy_response_end` sends `StreamChunk::End` and removes the entry

### node_metrics_service (`backend/src/services/node_metrics_service.rs`)

Per-node request/error/latency tracking. Metrics are recorded asynchronously (fire-and-forget) after each proxy request and stored as an embedded `NodeMetrics` document on the Node model.

```rust
/// Record a successful proxy request.
/// Uses exponential moving average (alpha=0.1) for latency.
/// Implemented as a MongoDB aggregation pipeline update for atomicity.
pub async fn record_success(
    db: &mongodb::Database,
    node_id: &str,
    latency_ms: u64,
) -> AppResult<()>;

/// Record a failed proxy request.
pub async fn record_error(
    db: &mongodb::Database,
    node_id: &str,
    error: &str,
) -> AppResult<()>;
```

---

## Backend Handlers

### node_admin.rs -- Node Management API

User-facing endpoints for managing nodes and bindings. All require standard `AuthUser` authentication (session/JWT/API key). Placed in `api_v1_human_only`.

```
POST   /api/v1/nodes/register-token                         Create a registration token
GET    /api/v1/nodes                                        List user's nodes
GET    /api/v1/nodes/{node_id}                              Get node details
DELETE /api/v1/nodes/{node_id}                              Delete/deregister a node
POST   /api/v1/nodes/{node_id}/rotate-token                 Rotate auth token + signing secret
GET    /api/v1/nodes/{node_id}/bindings                     List service bindings
POST   /api/v1/nodes/{node_id}/bindings                     Create a service binding
PATCH  /api/v1/nodes/{node_id}/bindings/{binding_id}        Update binding priority
DELETE /api/v1/nodes/{node_id}/bindings/{binding_id}        Remove a binding
```

**Request/Response schemas:**

```rust
// POST /nodes/register-token
#[derive(Deserialize)]
pub struct CreateRegistrationTokenRequest {
    pub name: String,  // 1-64 chars, alphanumeric + hyphens
}
#[derive(Serialize)]
pub struct CreateRegistrationTokenResponse {
    pub token_id: String,
    pub token: String,       // Raw token, shown only once: "nyx_nreg_..."
    pub name: String,
    pub expires_at: String,  // ISO 8601
}

// GET /nodes, GET /nodes/{node_id}
#[derive(Serialize)]
pub struct NodeInfo {
    pub id: String,
    pub name: String,
    pub status: String,
    pub is_connected: bool,  // Unexpired MongoDB connection_owner lease
    pub last_heartbeat_at: Option<String>,
    pub connected_at: Option<String>,
    pub metadata: Option<NodeMetadata>,
    pub metrics: Option<NodeMetricsInfo>,
    pub binding_count: u64,
    pub created_at: String,
}

#[derive(Serialize)]
pub struct NodeMetricsInfo {
    pub total_requests: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub success_rate: f64,     // computed: success_count / total_requests
    pub avg_latency_ms: f64,
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
    pub last_success_at: Option<String>,
}

// POST /nodes/{node_id}/rotate-token
#[derive(Serialize)]
pub struct RotateTokenResponse {
    pub auth_token: String,       // New raw token: "nyx_nauth_..."
    pub signing_secret: String,   // New raw signing secret
    pub message: String,
}

// GET /nodes/{node_id}/bindings
#[derive(Serialize)]
pub struct BindingInfo {
    pub id: String,
    pub service_id: String,
    pub service_name: String,
    pub service_slug: String,
    pub is_active: bool,
    pub priority: i32,
    pub created_at: String,
}

// PATCH /nodes/{node_id}/bindings/{binding_id}
#[derive(Deserialize)]
pub struct UpdateBindingRequest {
    pub priority: Option<i32>,
}

// POST /nodes/{node_id}/bindings
#[derive(Deserialize)]
pub struct CreateBindingRequest {
    pub service_id: String,
}
```

The owner node responses preserve the last machine profile for capability and
offline display. When the live owner has `capabilities_resolved=false`, the
response projects `machine.computer_ready=false` using the same node snapshot.
Once the current owner resolves capabilities, the response exposes that
profile’s driver readiness. The [desktop admission contract](MACHINE_NODES.md#d15-live-desktop-watch-the-agent-take-over-hand-back)
defines when a viewer can open the current connection.

### node_ws.rs -- WebSocket Handler

Handles WebSocket connections from node agents. Not behind standard auth middleware; authentication happens via the WS protocol.

```
GET /api/v1/nodes/ws    WebSocket upgrade (no standard auth)
```

```rust
/// WebSocket upgrade handler for node agent connections.
/// Authentication happens in the first message (register or auth).
/// If no valid auth message within 10 seconds, connection is closed.
pub async fn ws_handler(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse;

async fn handle_node_connection(state: AppState, socket: WebSocket) {
    // 1. Split into reader/writer
    // 2. Wait for auth/register message (10s timeout)
    // 3. Validate token, identify node
    // 4. Claim Node.connection_owner with this process and connection fence
    // 5. Register the local connection in NodeWsManager
    // 6. Spawn reader, writer, and owner-renewal tasks
    // 7. On disconnect: unregister and release only the matching owner fence
}
```

The claim is one atomic MongoDB compare-and-set. It succeeds when ownership is
absent, expired, or held by the same process generation. A reconnect on the
same process installs a new `connection_id`. Teardown from the older socket
cannot clear the replacement.

### admin_nodes.rs -- Admin Node Management

System-wide node management for admins. Requires admin role; no ownership check.

```
GET    /api/v1/admin/nodes                          List all nodes across all users (paginated)
GET    /api/v1/admin/nodes/{node_id}                Get node details (any user's node)
POST   /api/v1/admin/nodes/{node_id}/disconnect     Force-disconnect a node
DELETE /api/v1/admin/nodes/{node_id}                Admin force-delete a node
```

Disconnect and delete capture the current owner fence before they change the
node. They invalidate that exact owner in MongoDB, then use `NodeDispatch` to
close the socket on its owning replica. If that replica has crashed, its next
renewal cannot restore ownership and the lease expires normally.

```rust
#[derive(Deserialize)]
pub struct AdminNodeListQuery {
    pub page: Option<u64>,
    pub per_page: Option<u64>,
    pub status: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Serialize)]
pub struct AdminNodeInfo {
    pub id: String,
    pub name: String,
    pub user_id: String,
    pub user_email: Option<String>,
    pub status: String,
    pub is_connected: bool,
    pub last_heartbeat_at: Option<String>,
    pub connected_at: Option<String>,
    pub metadata: Option<NodeMetadata>,
    pub metrics: Option<NodeMetricsInfo>,
    pub binding_count: u64,
    pub created_at: String,
}
```

---

## Proxy Handler Integration

The node routing decision point is inserted in `execute_proxy()` after the approval check and before the identity headers / credential resolution block.

### Routing and failover

`execute_proxy()` resolves the route before it resolves credentials. For each
candidate, it asks `NodeDispatch` to send the request to the current fenced
owner. A local owner uses the process's `NodeWsManager`; a remote owner uses the
private listener. Both paths return the same dispatch outcome.

A failure can fall through to a fallback node only when the dispatch outcome
proves that the first node did not receive the request, or when the method is
safe to retry. An ambiguous peer failure widens the outcome to
`dispatched = true`. Each failover attempt gets a new `request_id` to avoid a
correlation collision.

The same dispatch boundary handles normal HTTP proxy requests, streaming HTTP
responses, SSH exec, SSH tunnels, browser terminals, downstream WebSocket
passthrough, and credential update or removal pushes. Administrative disconnect
and delete also use it. No node-bound handler reads the local connection map to
decide cluster connectivity.

### Streaming Responses

When the ingress replica receives `StreamChunk::Start`, it converts the channel
receiver into `axum::body::Body::from_stream()`. A remote owner forwards chunks
as they arrive. It does not buffer the complete response.

```rust
match response_type {
    ResponseType::Complete(response) => {
        // Standard: build response from NodeProxyResponse
    }
    ResponseType::Streaming(mut rx) => {
        let start = rx.recv().await.ok_or(AppError::NodeOffline(...))?;
        let StreamChunk::Start { status, headers } = start else { ... };

        let stream = async_stream::stream! {
            while let Some(chunk) = rx.recv().await {
                match chunk {
                    StreamChunk::Data(bytes) => yield Ok(Bytes::from(bytes)),
                    StreamChunk::End => break,
                    StreamChunk::Error(e) => { tracing::error!(%e); break; }
                    _ => {}
                }
            }
        };

        Ok(Response::builder()
            .status(status)
            .body(Body::from_stream(stream))?)
    }
}
```

### Backpressure

WebSocket does not have native backpressure. Mitigation strategies:

1. **Chunk size limit**: Each streaming chunk carries at most 64KB of raw payload. Larger downstream chunks are split.
2. **Bounded channel**: The streaming channel uses `mpsc::channel(256)`. If the channel is full, the node-side stream pauses (backpressure propagates to the downstream HTTP connection).
3. **Proxy timeout**: The overall proxy timeout still applies to streaming requests.
4. **Max stream duration**: A separate configurable max stream duration (default: 300 seconds, via `NODE_MAX_STREAM_DURATION_SECS`) prevents runaway streams.

### Audit Trail

Node-routed proxy requests include extra fields in audit data:

```json
{
    "service_id": "...",
    "method": "POST",
    "path": "/v1/chat/completions",
    "response_status": 200,
    "routed_via": "node",
    "node_id": "..."
}
```

The ingress replica owns billing reservation, forwarded marking, byte
accounting, settlement, metrics, and audit emission. The internal owner only
performs node egress, so a remote operation is never billed or audited twice.

---

## Inter-replica authentication

The internal router listens on `INTERNAL_BIND_ADDR`, separate from the public
Axum listener. Kubernetes exposes that port only through the
`nyxid-backend-headless` Service. No public route mounts the internal handlers.

Each request signature binds the protocol version, method, path, timestamp,
nonce, and SHA-256 body digest. The receiver checks all of these conditions:

1. The request arrived on the private listener.
2. The timestamp is within `INTERNAL_AUTH_MAX_SKEW_SECS`.
3. The HMAC matches in constant time.
4. MongoDB accepts the nonce as a unique replay record.
5. A node-bound request carries the current full owner fence.

Binary proxy bodies and duplex frames use base64 on the inter-replica JSON wire.
The internal HTTP and WebSocket message ceilings are derived from the configured
raw proxy body limit, including base64 expansion and envelope overhead.
Internal WebSockets claim the nonce before upgrade, then require the opening
envelope within `INTERNAL_DUPLEX_HANDSHAKE_TIMEOUT_SECS` and verify that it
matches the body digest signed in the upgrade headers.

The nonce collection has a unique index and a TTL index. The atomic insert is
the replay decision across all replicas. `INTERNAL_DISPATCH_HMAC_KEY` can set a
shared 32-byte key explicitly. Otherwise, each replica derives the same
domain-separated key from `ENCRYPTION_KEY`.

Authentication failures return a generic unauthorized response. Internal URLs,
signatures, nonces, and verification details do not appear in external errors
or audit data.

---

## HMAC Request Signing

### Shared Secret Lifecycle

- **Generated** server-side during registration: 32 bytes of cryptographic randomness, hex-encoded
- **Stored** server-side as a SHA-256 hash in `Node.signing_secret_hash`
- **Delivered** to the node agent in the `register_ok` WebSocket message (raw, shown once)
- **Stored** on the node agent as AES-256-GCM encrypted ciphertext in the config file (or in OS keychain)
- **Rotated** alongside auth token rotation (`rotate-token` endpoint returns both new auth token and new signing secret)
- **Configurable**: `NODE_HMAC_SIGNING_ENABLED` (default: `true`) controls server signing for ordinary proxy requests. Upgraded agents require signed HTTP proxy requests and return a non-retryable 403 for unsigned frames. Enable signing on all server replicas before upgrading HTTP proxy agents

### Signature Computation

The server signs ordinary HTTP requests on legacy connections with HMAC-SHA256 over the following canonical string. The negotiated encodings are specified in [the node wire protocol](NODE_PROXY_PROTOCOL.md#http-destination-signature-v2).

```
HMAC-SHA256(
    key = shared_secret_bytes,
    message = "{timestamp}\n{nonce}\n{method}\n{path}\n{query_or_empty}\n{body_b64_or_empty}"
)
```

The signature is hex-encoded in the `signature` field of the proxy_request message.

```rust
fn compute_hmac_signature(
    secret: &[u8],
    timestamp: &str,
    nonce: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: Option<&[u8]>,
) -> String {
    let body_b64 = body
        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
        .unwrap_or_default();

    let message = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        timestamp, nonce, method, path,
        query.unwrap_or(""),
        body_b64,
    );

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}
```

### Node-Side Verification

The node agent verifies signatures using constant-time comparison:

```rust
fn verify_request_signature(
    request: &serde_json::Value,
    secret: &str,
    expected_signature: &str,
) -> bool {
    // Recompute HMAC over the same canonical string
    // Use mac.verify_slice() for constant-time comparison
}
```

### Replay Protection

- **Timestamp check**: Node rejects requests with timestamps older than 5 minutes (`MAX_TIMESTAMP_SKEW_SECS = 300`)
- **Nonce tracking**: Node maintains a bounded set of recently seen nonces (last 10,000). Duplicate nonces are rejected. Nonces older than the timestamp skew window are evicted.

---

## Heartbeat and Health

### Server-side heartbeat task

A background task runs at `NODE_HEARTBEAT_INTERVAL_SECS` (default: 30s) intervals:

```rust
// Spawned in main.rs
tokio::spawn(async move {
    let mut interval = tokio::time::interval(Duration::from_secs(heartbeat_interval));
    loop {
        interval.tick().await;
        node_ws_manager_heartbeat_sweep(&db, &ws_manager, heartbeat_timeout).await;
    }
});
```

Each replica sweeps only the sockets in its local `NodeWsManager`. It reads
active node IDs and heartbeat timestamps in pages. It checks missing or stale
nodes again individually before disconnecting the matching connection. A failed
page read triggers individual checks for the whole page. A read error cannot
establish a timeout or a deletion. Surviving sockets receive `heartbeat_ping`.
The separate owner lease sweep renews the matching MongoDB owner fence.
If renewal loses its fence, the replica closes that local socket and its
pending operations.

Any replica may clear an owner whose `expires_at` is in the past. The cleanup
update matches the expired fence before it marks the node offline. A replica
therefore cannot mark a node offline merely because another process owns its
socket, and stale cleanup cannot clear a new connection.

### Health-Aware Routing

The routing service uses metrics to skip unhealthy nodes during failover:

```rust
// Skip nodes with >50% error rate (if they have enough samples)
if node.metrics.total_requests > 10 {
    let error_rate = node.metrics.error_count as f64 / node.metrics.total_requests as f64;
    if error_rate > 0.5 {
        tracing::warn!(node_id = %node.id, error_rate, "Skipping unhealthy node");
        continue;
    }
}
```

---

## Node Agent Code

The node agent lives in the `nyxid` CLI (`cli/src/node/`). The former standalone `node-agent/` crate has been removed.

### Key Dependencies

```toml
tokio-tungstenite   # WebSocket client (with rustls-tls)
reqwest             # HTTP client for downstream requests (with stream support)
clap                # CLI parsing
toml                # Config file format
aes-gcm             # Local credential encryption
hmac + sha2         # HMAC signature verification
zeroize             # Secure memory cleanup
directories         # Platform-specific config paths
```

### Configuration File

Default path: `~/.nyxid-node/config.toml` (overridable with `--config`).

```toml
storage_backend = "file"  # or "keychain"

[server]
url = "wss://auth.nyxid.dev/api/v1/nodes/ws"
proxy_max_body_size = 104857600  # Raw HTTP body; WS allowance includes base64 + envelope

[node]
id = "uuid-string"
name = "my-home-server"
auth_token_encrypted = "base64-of-aes-gcm-ciphertext"

[credentials.openai]
injection_method = "header"
header_name = "Authorization"
header_value_encrypted = "base64-of-aes-gcm-ciphertext"

[signing]
shared_secret_encrypted = "base64-of-aes-gcm-ciphertext"
```

### Secret Storage Backends

**File backend** (default): Secrets are encrypted with AES-256-GCM using a file-based key at `~/.nyxid-node/.keyfile` (32-byte random key, permissions 0600). Works on all platforms including headless servers and containers.

**Keychain backend** (`--keychain` at registration): Secrets are stored in the OS keychain (macOS Keychain, Windows Credential Manager, Linux Secret Service). The config file contains only non-secret metadata.

Migration between backends: `nyxid node migrate --to keychain` or `nyxid node migrate --to file`.

### WebSocket Client

The connection loop delays every retry, including clean closes, EOF, read errors,
and authentication/ownership rejection. The delay is sampled from half to all
of a doubling window: 1–2s, 2–4s, 4–8s, 8–16s, 16–32s, then 30–60s. Jitter
spreads reconnecting fleets. Only at least 60 seconds in the authenticated
serving loop resets the window; connect/auth time and teardown time do not count.
Shutdown interrupts both the connection and the retry sleep.

A single lifecycle connects via TLS WebSocket, sends `auth`, waits for `auth_ok`,
then handles heartbeat and proxy messages. NyxID sends `auth_ok` and records
`Node connected via WebSocket` only after claiming the MongoDB owner lease and
publishing the local connection. A live lease from another generation, including
one left by a crashed process, rejects the handshake with Close `4008` until
release or expiry (`NODE_OWNER_LEASE_TTL_SECS`, default 90s). Restarting with the
same `INSTANCE_NAME` does not bypass generation fencing. This ordering also
makes older CLI versions enter their existing authentication-error backoff.
`register_ok` remains the one-time registration response carrying credentials.

Same-node claim/publication is serialized locally, while MongoDB preserves
cross-replica exclusivity. Replacement and removal signal the writer separately
from its bounded data queue, so a full queue or retained sender cannot strand an
idle reader or socket reservation. Writer completion ends the reader, and
cleanup matches the exact connection and generation before releasing ownership.
Handshake acknowledgements and terminal Close delivery have 10-second bounds.
Established data writes retain the configured heartbeat and operation timeout
policies; they have no separate short upload deadline. Lifecycle cancellation
interrupts a blocked write, including a large proxy upload.

### Proxy Executor

Handles both standard and streaming proxy responses:

1. Verify the negotiated request signature
2. Check local destination authorization, then look up the service credential
3. Build the downstream HTTP request with forwarded headers
4. Inject credentials (header or query parameter)
5. Attach the request body (base64-decoded)
6. Execute the request
7. If the response is SSE/streaming (`text/event-stream`), use the streaming path
8. Otherwise, collect the full response and send a single `proxy_response`

HTTP write preconditions (`If-Match` and `If-Unmodified-Since`) pass through the
backend's shared header policy for both direct and node-routed requests. The node
executor does not apply a second header allowlist; no node upgrade is required
for these headers. Older backend replicas still strip them until upgraded.
Authentication, cookies, hop-by-hop and infrastructure identity headers remain
excluded from caller passthrough. Downstream 409 and 428 responses retain their
status and body.

Exact assistant approvals bind these precondition values with the other semantic
request headers. Changing a revision, or removing its condition, requires a new
exact approval; an approved conditional write must not become an unconditional
overwrite. Catalog/credential execution-authority digests remain unchanged.
Durable operations require these headers to be declared by the endpoint and
covered by the grant's header constraints, like the existing read preconditions.

**Streaming path:**

```rust
async fn stream_proxy_response(
    request_id: &str,
    response: reqwest::Response,
    tx: &mpsc::UnboundedSender<String>,
) {
    // Send proxy_response_start with status + headers
    // Stream chunks using negotiated binary frames, with JSON/base64 fallback
    // Send proxy_response_end when the stream completes
    // On error, send proxy_error instead
}
```

### Credential Store

```rust
#[derive(Clone)]
pub struct CredentialStore {
    credentials: Arc<HashMap<String, ServiceCredential>>,
}

pub struct ServiceCredential {
    pub service_slug: String,
    pub injection_method: String, // "header" or "query_param"
    pub header_name: String,
    pub header_value: String,     // decrypted value
    pub param_name: String,       // for query_param injection
    pub param_value: String,
}
```

### Graceful Shutdown

On SIGINT/SIGTERM, the agent stops accepting new proxy requests and drains in-flight requests with a 30-second deadline before forcing shutdown.

---

## AppState Integration

```rust
pub struct AppState {
    // ... existing fields ...
    pub node_ws_manager: Arc<NodeWsManager>,
    pub node_dispatch: Arc<NodeDispatch>,
}
```

`NodeWsManager` owns only local sockets. `NodeDispatch` combines it with the
MongoDB owner store, the replica identity, and the authenticated internal HTTP
client.

---

## Error Handling

Error variants for node operations (8000-series):

```rust
#[error("Node not found: {0}")]
NodeNotFound(String),           // 8000, HTTP 404

#[error("Node offline: {0}")]
NodeOffline(String),            // 8001, HTTP 503

#[error("Node proxy timeout")]
NodeProxyTimeout,               // 8002, HTTP 504

#[error("Node registration failed: {0}")]
NodeRegistrationFailed(String), // 8003, HTTP 400
```

---

## Environment Variables

All optional with sensible defaults:

| Variable | Default | Description |
|----------|---------|-------------|
| `NODE_HEARTBEAT_INTERVAL_SECS` | `30` | Heartbeat ping interval |
| `NODE_HEARTBEAT_TIMEOUT_SECS` | `90` | Mark offline after N seconds without heartbeat |
| `NODE_PROXY_TIMEOUT_SECS` | `30` | Timeout for proxy requests through nodes |
| `NODE_REGISTRATION_TOKEN_TTL_SECS` | `3600` | Registration token validity (1 hour) |
| `NODE_MAX_PER_USER` | `10` | Maximum nodes per user |
| `NODE_MAX_WS_CONNECTIONS` | `100` | Maximum concurrent node WebSocket connections per replica |
| `NODE_MAX_STREAM_DURATION_SECS` | `300` | Maximum duration for streaming proxy responses |
| `NODE_HMAC_SIGNING_ENABLED` | `true` | Enable HMAC request signing for node proxy |
| `NODE_OWNER_LEASE_TTL_SECS` | `90` | Owner lifetime without a successful renewal |
| `NODE_OWNER_LEASE_RENEW_SECS` | `30` | Owner renewal interval |
| `INTERNAL_BIND_ADDR` | `127.0.0.1:3002` | Private inter-replica listener address |
| `INTERNAL_ADVERTISE_URL` | pod IP, then host name, on port 3002 | Peer-reachable private URL stored in owner records |

See [Environment variables](ENV.md#cluster-coordination) for internal HMAC,
nonce, and shared lease settings.

---

## Frontend

### Types (`frontend/src/types/`)

```typescript
interface NodeInfo {
    readonly id: string;
    readonly name: string;
    readonly status: string;
    readonly is_connected: boolean;
    readonly last_heartbeat_at: string | null;
    readonly connected_at: string | null;
    readonly metadata: NodeMetadata | null;
    readonly metrics: NodeMetricsInfo | null;
    readonly binding_count: number;
    readonly created_at: string;
}

interface NodeMetricsInfo {
    readonly total_requests: number;
    readonly success_count: number;
    readonly error_count: number;
    readonly success_rate: number;
    readonly avg_latency_ms: number;
    readonly last_error: string | null;
    readonly last_error_at: string | null;
    readonly last_success_at: string | null;
}

interface AdminNodeInfo extends NodeInfo {
    readonly user_id: string;
    readonly user_email: string | null;
}
```

### Hooks (`frontend/src/hooks/use-nodes.ts`, `use-admin-nodes.ts`)

```typescript
// Query hooks
useNodes()                              // GET /nodes
useNode(nodeId: string)                 // GET /nodes/{nodeId}
useNodeBindings(nodeId: string)         // GET /nodes/{nodeId}/bindings

// Mutation hooks
useCreateRegistrationToken()            // POST /nodes/register-token
useDeleteNode()                         // DELETE /nodes/{nodeId}
useRotateNodeToken()                    // POST /nodes/{nodeId}/rotate-token
useCreateBinding()                      // POST /nodes/{nodeId}/bindings
useDeleteBinding()                      // DELETE /nodes/{nodeId}/bindings/{bindingId}
useUpdateBindingPriority()              // PATCH /nodes/{nodeId}/bindings/{bindingId}
```

### Schemas (`frontend/src/schemas/nodes.ts`)

```typescript
const createRegistrationTokenSchema = z.object({
    name: z.string()
        .min(1, "Name is required")
        .max(64, "Name must be 64 characters or less")
        .regex(/^[a-z0-9][a-z0-9-]*[a-z0-9]$/, "Lowercase alphanumeric and hyphens only"),
});

const createBindingSchema = z.object({
    service_id: z.string().uuid("Invalid service ID"),
});
```

### Pages

| Page | Route | Description |
|------|-------|-------------|
| `pages/nodes.tsx` | `/nodes` | Node list with status indicators and management actions |
| `pages/node-detail.tsx` | `/nodes/$nodeId` | Node detail: status, metadata, metrics, bindings, token management |
| `pages/admin-nodes.tsx` | `/admin/nodes` | Admin: all nodes across all users, filter/search, force-disconnect/delete |

---

## Route Registration

Node management routes in `api_v1_human_only`:

```rust
let node_routes = Router::new()
    .route("/register-token", post(node_admin::create_registration_token))
    .route("/", get(node_admin::list_nodes))
    .route("/{node_id}", get(node_admin::get_node))
    .route("/{node_id}", delete(node_admin::delete_node))
    .route("/{node_id}/rotate-token", post(node_admin::rotate_token))
    .route("/{node_id}/bindings", get(node_admin::list_bindings))
    .route("/{node_id}/bindings", post(node_admin::create_binding))
    .route("/{node_id}/bindings/{binding_id}", patch(node_admin::update_binding))
    .route("/{node_id}/bindings/{binding_id}", delete(node_admin::delete_binding));
```

WebSocket route outside authenticated routes:

```rust
.route("/api/v1/nodes/ws", get(node_ws::ws_handler))
```

Admin routes under the admin router:

```rust
.route("/admin/nodes", get(admin_nodes::admin_list_nodes))
.route("/admin/nodes/{node_id}", get(admin_nodes::admin_get_node))
.route("/admin/nodes/{node_id}", delete(admin_nodes::admin_delete_node))
.route("/admin/nodes/{node_id}/disconnect", post(admin_nodes::admin_disconnect_node))
```

---

## Security Considerations

### Token Security
- Registration tokens (`nyx_nreg_`) and auth tokens (`nyx_nauth_`) are 32-byte cryptographic random values
- Only SHA-256 hashes are stored in the database; raw tokens are shown once
- Distinguishable prefixes enable identification and leak scanning
- Registration tokens are one-time use with configurable TTL

### Credential Isolation
- Catalog master credentials always use NyxID server transport, including legacy internal services without `platform_key`. HTTP/WebSocket and MCP ignore existing owner `NodeServiceBinding` routes for these rows. This is intentional hardening in 0.20: a server-held operator key must never be forwarded to an owner node. Services using a node-owned credential retain node routing; explicit platform-bound connections reject `node_id` changes with a validation error.
- Credentials never transit through NyxID when using node proxy
- NyxID sends only request metadata (method, path, headers, body) to the node
- The node injects credentials locally before forwarding to the downstream service

### ACL Enforcement
- NyxID validates service bindings before forwarding to a node
- A node can only receive requests for services it has active bindings for
- Bindings are checked server-side, not trusting the node's self-reported capabilities

### WebSocket Security
- Connections must use WSS (TLS) in production
- Auth tokens are sent in the initial WS message, not as URL parameters (avoids server logs)
- Connections without valid auth within 10 seconds are terminated
- Heartbeat mechanism detects stale connections
- MongoDB owner fences prevent a stale replica or socket from dispatching
- Inter-replica requests require HMAC authentication and a shared replay check

### Node Limits
- Configurable max nodes per user (default: 10) prevents abuse
- Each replica admits up to 32 pending handshakes. Authenticated sockets use `NODE_MAX_WS_CONNECTIONS` (default 100).
- Proxy requests through nodes have a timeout (default: 30s)
- Streaming responses have a max duration (default: 300s)

### Audit Trail
- Node lifecycle mutations (registration-token creation, auth-token rotation, owner/admin/NyxBot node deletion, admin disconnect when clearing a live `connection_owner`, ownership transfer, pending-credential creation and cancellation, service-binding creation, priority update and deletion, and device onboarding creation and revocation) commit metadata-only `security_effect_intents` in the same `WriteConcern::majority()` transaction as the state change; the relay appends each stable UUID to the hash-chained audit log once. Owner and admin node deletion share the same transactional retirement cleanup (active bindings deactivated, pending credentials removed, `user_services.node_id` unset, `state_version` incremented). Post-commit WebSocket disconnects on delete and rotation log a warning on transport failure without reversing or failing the committed mutation. No-op binding updates (`priority: null`) enforce write authority and active-binding existence without writing or emitting an audit entry.
- Proxy requests routed through nodes include `routed_via: "node"` and `node_id` in audit data
- Node connection/disconnection events are logged

## HTTP cancellation for priority service pools

The CLI advertises `http_cancellation` in its live node capabilities. Priority
pools require that capability on eligible selected/fallback node routes; discovery
reports `node_upgrade_required` until the agent is upgraded and reconnected.
Catalog master/platform credentials continue to use server transport and ignore
legacy owner-node bindings. Legacy round-robin/weighted pools retain their existing
transport eligibility.

The backend owns a pending guard from dispatch through response completion.
Header timeout (including the manager's own timeout), request/response drop,
stream overflow and connection loss terminate correlation and send `proxy_cancel`
when the connection remains writable. Stream receivers own their cancellation
guard; no observer retains a sender that could keep a terminated stream alive.
Normal End disarms cancellation. Remote dispatch retains the owner/session fence
and propagates cancellation to the owner. The CLI tracks HTTP tasks by request ID
and aborts the provider request on `proxy_cancel` or connection shutdown.

See [Service pool routing architecture](SERVICE_POOL_ROUTING_PROOF.md) for the
attempt deadlines, replay evidence and durable accounting that depend on this
transport lifecycle.
